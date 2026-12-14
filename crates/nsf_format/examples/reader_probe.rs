//! Phase 6 fixture, conversion, and malformed-input checks through the public API.

#[path = "../../nsf_system/examples/support/nsfplay.rs"]
mod nsfplay;

use nsf_format::{parse, ChunkId, FileVariant, NsfError, NsfFile, NsfWarning, Region, Vrc7Variant};
use sha2::{Digest, Sha256};
use std::{fs, panic::catch_unwind, path::Path, process::ExitCode};

struct Example {
    file: &'static str,
    songs: u8,
    start: u8,
    addresses: [u16; 3],
    rates: [u16; 2],
    banks: [u8; 8],
    sha256: &'static str,
}

const EXAMPLES: [Example; 7] = [
    Example {
        file: "Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf",
        songs: 34, start: 1, addresses: [0xc000, 0xff40, 0xd470],
        rates: [16666, 0], banks: [0; 8],
        sha256: "6ba6300f4a068881c76e0a5f3b2a487259f3c052ccdb99e76b67193229145177",
    },
    Example {
        file: "Mega Man 2 [RockMan 2 - Dr. Wily no Nazo] (1988-12-24)(Capcom).nsf",
        songs: 24, start: 1, addresses: [0x8000, 0xc000, 0xc020],
        rates: [16666, 0], banks: [0, 1, 2, 3, 4, 0, 0, 0],
        sha256: "8ebabb08916cd49c495a5ada57dd9b99c6a8ac08556ed9a1405b58e1483e388a",
    },
    Example {
        file: "Teenage Mutant Ninja Turtles [Gekikame Ninja Den] (1989-05-12)(Konami).nsf",
        songs: 16, start: 1, addresses: [0x8000, 0xc000, 0x8644],
        rates: [16666, 0], banks: [0; 8],
        sha256: "f220e8d069e321f392526d41e46f5d0f72966d5a22e56d2b269607c678bd58d9",
    },
    Example {
        file: "Teenage Mutant Ninja Turtles II - The Arcade Game [Teenage Mutant Ninja Turtles] (1990-12-07)(Konami).nsf",
        songs: 120, start: 96, addresses: [0x8000, 0xdb10, 0xc95c],
        rates: [16666, 0], banks: [0, 0, 0, 0, 8, 9, 10, 11],
        sha256: "fc8b7d16275f2b7ac99e8269d6dd7cbcda439faf02a020f2d7813239eb43972d",
    },
    Example {
        file: "Teenage Mutant Ninja Turtles III - The Manhattan Project [Teenage Mutant Ninja Turtles II - The Manhattan Project] (1991-12-13)(Konami).nsf",
        songs: 30, start: 1, addresses: [0x8000, 0xfec0, 0xa1a1],
        rates: [16640, 0], banks: [8, 8, 0, 1, 1, 2, 8, 8],
        sha256: "f952e28344225ffcb755b516bcedd6ad90c4499eaf30628907cedfb44553fac6",
    },
    Example {
        file: "Tetris (1989-11)(Nintendo R&D1)(Nintendo).nsf",
        songs: 31, start: 1, addresses: [0x8000, 0x8000, 0xe000],
        rates: [16666, 0], banks: [0; 8],
        sha256: "5b4aaa53005a7d4bfc41083d46f524131b0c4602be65e8df7097c656c4502a92",
    },
    Example {
        file: "The Adventures Of Bayou Billy (SFX).nsf",
        songs: 103, start: 1, addresses: [0x8000, 0xfe80, 0xabca],
        rates: [16666, 20000], banks: [0; 8],
        sha256: "27da3a18aa632860364312bbfe965e223d47e797f45c7e69efff80580ab5020b",
    },
];

const AUDIO_TESTS: [(&str, FileVariant, u8, u8); 28] = {
    use FileVariant::{Nsf1, Nsf2};
    [
        ("nsf2_init_no_play", Nsf2, 0, 0x60),
        ("nsf2_init_play", Nsf2, 0, 0x20),
        ("nsf2_irq", Nsf2, 0, 0x10),
        ("nsf2_saw_song", Nsf2, 0, 0x30),
        ("nsf_init_y", Nsf1, 0, 0),
        ("db_apu", Nsf1, 0, 0),
        ("dac_square", Nsf1, 0, 0),
        ("dac_tnd0", Nsf1, 0, 0),
        ("dac_tnd1", Nsf1, 0, 0),
        ("dac_tnd2", Nsf1, 0, 0),
        ("dac_tnd3", Nsf1, 0, 0),
        ("tri_silence", Nsf1, 0, 0),
        ("db_vrc6", Nsf1, 1, 0),
        ("db_vrc7", Nsf1, 2, 0),
        ("test_vrc7", Nsf1, 2, 0),
        ("patch_vrc7", Nsf1, 2, 0),
        ("clip_vrc7", Nsf1, 2, 0),
        ("noise_vrc7", Nsf1, 2, 0),
        ("db_fds", Nsf1, 4, 0),
        ("db_mmc5", Nsf1, 8, 0),
        ("db_n163", Nsf1, 16, 0),
        ("test_n163_longwave", Nsf1, 16, 0),
        ("db_5b", Nsf1, 32, 0),
        ("clip_5b", Nsf1, 32, 0),
        ("envelope_5b", Nsf1, 32, 0),
        ("noise_5b", Nsf1, 32, 0),
        ("phase_5b", Nsf1, 32, 0),
        ("sweep_5b", Nsf1, 32, 0),
    ]
};

struct ChipFixture(&'static str, u8, u8, u8, [u16; 2], bool);

const CHIP_FILES: [ChipFixture; 7] = [
    ChipFixture(
        "Mouryou Senki Madara (1990-03-30)(-)(Konami)",
        39,
        1,
        0,
        [16640, 0],
        true,
    ),
    ChipFixture(
        "Lagrange Point (VRC7)(1991-04-26)(-)(Konami)",
        96,
        2,
        0,
        [16666, 0],
        true,
    ),
    ChipFixture(
        "Zelda no Densetsu - The Hyrule Fantasy (FDS)(1986-02-21)(Nintendo EAD)(Nintendo)",
        36,
        4,
        0,
        [16639, 19997],
        true,
    ),
    ChipFixture(
        "Just Breed (1992-12-15)(Random House)(Enix)",
        34,
        8,
        0,
        [16640, 0],
        true,
    ),
    ChipFixture(
        "King of Kings (1988-12-09)(Atlus)(Namco)",
        37,
        16,
        0,
        [16666, 0],
        false,
    ),
    ChipFixture(
        "Gimmick! [Mr. Gimmick] (1992-01-31)(-)(Sunsoft)",
        106,
        32,
        0,
        [16666, 0],
        true,
    ),
    ChipFixture(
        "Gimmick! EUR [Mr. Gimmick] (1992-01-31)(-)(Sunsoft)",
        106,
        0,
        1,
        [20000, 20000],
        true,
    ),
];

fn chunk(out: &mut Vec<u8>, id: &ChunkId, data: &[u8]) {
    out.extend(
        u32::try_from(data.len())
            .expect("fixture chunk size")
            .to_le_bytes(),
    );
    out.extend(id);
    out.extend(data);
}

fn conversions(root: &Path) {
    let out = root
        .join("_local")
        .join("runtime-tests")
        .join("nsf-gen")
        .join("nsfe");
    fs::create_dir_all(&out).expect("create generated NSFe fixture directory");
    let tool = nsfplay::Tool::open(nsfplay::default_tool_path()).expect("open NSFPlay reference");
    for (index, row) in EXAMPLES.iter().enumerate() {
        let source = root.join("_local").join("nsf-examples").join(row.file);
        let bytes = read(&source);
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            row.sha256,
            "{}",
            row.file
        );
        let original = parse(&bytes).expect(row.file);
        let h = original.header();
        assert_eq!(original.variant(), FileVariant::Nsf1, "{}", row.file);
        assert_eq!(
            [
                h.songs,
                h.starting_song + 1,
                h.region_byte,
                h.expansion_bits
            ],
            [row.songs, row.start, 0, 0],
            "{}",
            row.file
        );
        assert_eq!(
            [h.load_address, h.init_address, h.play_address],
            row.addresses,
            "{}",
            row.file
        );
        assert_eq!([h.rates.ntsc_us, h.rates.pal_us], row.rates, "{}", row.file);
        assert_eq!(
            h.banks,
            (row.banks != [0; 8]).then_some(row.banks),
            "{}",
            row.file
        );

        let mut converted = b"NSFE".to_vec();
        let mut info: Vec<_> = row
            .addresses
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        info.extend([0, 0, row.songs, row.start - 1]);
        chunk(&mut converted, b"INFO", &info);
        chunk(&mut converted, b"DATA", &bytes[128..]);
        let mut ids = vec![*b"INFO", *b"DATA"];
        if row.banks != [0; 8] {
            chunk(&mut converted, b"BANK", &row.banks);
            ids.push(*b"BANK");
        }
        let rates: Vec<_> = row.rates.into_iter().flat_map(u16::to_le_bytes).collect();
        chunk(&mut converted, b"RATE", &rates);
        let meta = original.metadata();
        let mut auth = Vec::new();
        for field in [&meta.title, &meta.artist, &meta.copyright] {
            auth.extend(field.as_deref().unwrap_or_default().as_bytes());
            auth.push(0);
        }
        chunk(&mut converted, b"auth", &auth);
        let playlist: Vec<_> = (0..row.songs).collect();
        let defaults = vec![0xff; usize::from(row.songs) * 4];
        chunk(&mut converted, b"tlbl", &vec![0; usize::from(row.songs)]);
        chunk(&mut converted, b"time", &defaults);
        chunk(&mut converted, b"fade", &defaults);
        chunk(&mut converted, b"plst", &playlist);
        chunk(&mut converted, b"NEND", &[]);
        ids.extend([
            *b"RATE", *b"auth", *b"tlbl", *b"time", *b"fade", *b"plst", *b"NEND",
        ]);
        let parsed = parse(&converted).expect("converted NSFe");
        assert_eq!(parsed.variant(), FileVariant::Nsfe);
        assert_eq!(parsed.chunk_ids(), ids);
        assert_eq!(parsed.header(), h);
        assert_eq!(parsed.program(), original.program());
        assert_eq!(parsed.metadata().title, meta.title);
        assert_eq!(parsed.metadata().artist, meta.artist);
        assert_eq!(parsed.metadata().copyright, meta.copyright);
        assert_eq!(parsed.metadata().playlist, Some(playlist.as_slice()));
        assert_eq!(
            parsed.metadata().track_labels,
            vec![String::new(); playlist.len()]
        );
        assert_eq!(parsed.metadata().times_ms, vec![-1; playlist.len()]);
        assert_eq!(parsed.metadata().fades_ms, vec![-1; playlist.len()]);

        let stem = format!("example-{}", index + 1);
        let target = out.join(format!("{stem}.nsfe"));
        fs::write(&target, &converted).expect("write converted fixture");
        let render = |path: &Path, suffix| {
            let log = out.join(format!("{stem}-{suffix}.log"));
            let wav = out.join(format!("{stem}-{suffix}.wav"));
            tool.render(&nsfplay::Render {
                nsf: path,
                track: u32::from(row.start),
                ms: 1_000,
                mask: None,
                log: Some(&log),
                config: &[],
                wav: &wav,
            })
            .expect("NSFPlay conversion render");
            (
                fs::read_to_string(log).expect("read reference log"),
                nsfplay::read_wav(&wav).expect("read reference PCM"),
            )
        };
        let (source_log, source_pcm) = render(&source, "nsf");
        let (target_log, target_pcm) = render(&target, "nsfe");
        let groups = nsfplay::parse_log(&source_log).expect("source register log");
        assert!(
            groups.len() > 1 && groups.iter().any(|writes| !writes.is_empty()),
            "{}",
            row.file
        );
        assert_eq!(
            nsfplay::parse_log(&target_log).expect("converted register log"),
            groups,
            "{}",
            row.file
        );
        assert!(!source_pcm.is_empty(), "{}", row.file);
        assert_eq!(target_pcm, source_pcm, "{}", row.file);
    }
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn fetched(root: &Path) {
    let fixture = root.join("_local").join("nsf-tests");
    for (name, variant, chips, flags) in AUDIO_TESTS {
        let bytes = read(&fixture.join("at").join(format!("{name}.nsf")));
        let file = parse(&bytes).expect(name);
        assert_eq!(
            (
                file.variant(),
                file.header().expansion_bits,
                file.header().nsf2_flags
            ),
            (variant, chips, flags),
            "{name}"
        );
        let flags_and_size = match name {
            "nsf_init_y" => Some(106),
            "nsf2_init_no_play" | "nsf2_init_play" | "nsf2_irq" => Some(8192),
            _ => None,
        };
        let features = file.features();
        assert_eq!(
            (
                features.irq,
                features.non_returning_init,
                features.suppressed_play
            ),
            (flags & 0x10 != 0, flags & 0x20 != 0, flags & 0x40 != 0),
            "{name}"
        );
        if let Some(size) = flags_and_size {
            assert_eq!(file.program(), &bytes[128..128 + size], "{name}");
            assert_eq!(file.chunk_ids(), [*b"text"], "{name}");
            assert!(
                file.metadata()
                    .text
                    .as_ref()
                    .is_some_and(|text| !text.is_empty()),
                "{name}"
            );
        } else {
            assert_eq!(file.program(), &bytes[128..], "{name}");
            assert!(file.chunk_ids().is_empty(), "{name}");
        }
    }
    for ChipFixture(name, songs, chips, region, rates, banked) in CHIP_FILES {
        let bytes = read(&fixture.join("jw").join(format!("{name}.nsf")));
        let file = parse(&bytes).expect(name);
        let h = file.header();
        assert_eq!(
            (
                h.songs,
                h.expansion_bits,
                h.region_byte,
                [h.rates.ntsc_us, h.rates.pal_us],
                file.features().banked
            ),
            (songs, chips, region, rates, banked),
            "{name}"
        );
        assert!(
            h.regions.supports(if region == 1 {
                Region::Pal
            } else {
                Region::Ntsc
            }),
            "{name}"
        );
    }
}

fn nsf() -> Vec<u8> {
    let mut image = vec![0; 129];
    image[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    image[9] = 0x80;
    image
}

fn nsfe() -> Vec<u8> {
    let mut image = b"NSFE".to_vec();
    chunk(&mut image, b"INFO", &[0, 0x80, 0, 0x80, 0, 0x80, 0, 2, 2]);
    image
}

fn no_panic(bytes: &[u8]) -> Result<NsfFile<'_>, NsfError> {
    catch_unwind(|| parse(bytes)).expect("reader panicked")
}

fn malformed() -> usize {
    let mut count = 0;
    let mut check = |bytes: &[u8], expected| {
        assert_eq!(no_panic(bytes), Err(expected));
        count += 1;
    };
    let image = nsf();
    for len in 0..128 {
        check(
            &image[..len],
            NsfError::Truncated {
                needed: 128,
                available: len,
            },
        );
    }
    let mut image = image;
    image[0] = b'X';
    check(&image, NsfError::BadMagic);
    image[0] = b'N';
    image[5] = 3;
    check(&image, NsfError::UnsupportedVersion(3));
    image[5] = 2;
    image[124] = 0x80;
    check(&image, NsfError::MissingRequiredMetadata);
    image[124] = 0;
    image[125] = 2;
    check(
        &image,
        NsfError::Truncated {
            needed: 130,
            available: 129,
        },
    );
    image[125] = 0;
    image[6] = 0;
    check(&image, NsfError::InvalidSongCount);
    image[6] = 1;
    image[7] = 255;
    check(
        &image,
        NsfError::InvalidStartingSong {
            index: 254,
            songs: 1,
        },
    );
    image[7] = 1;
    image[9] = 0x7f;
    check(&image, NsfError::InvalidLoadAddress(0x7f00));
    image[9] = 0x80;
    image.resize(128 + 32769, 0);
    check(
        &image,
        NsfError::ProgramTooLarge {
            size: 32769,
            limit: 32768,
        },
    );
    image[112] = 1;
    image[8] = 1;
    image.resize(128 + 1_048_576, 0);
    check(
        &image,
        NsfError::ProgramTooLarge {
            size: 1_048_576,
            limit: 1_048_575,
        },
    );
    image.pop();
    assert_eq!(
        no_panic(&image)
            .expect("maximum padded bank image")
            .program()
            .len(),
        1_048_575
    );

    let mut image = nsfe();
    let offset = image.len();
    image.extend(b"\xff\xff\xff\xffDATA");
    check(
        &image,
        NsfError::MalformedChunk {
            id: *b"DATA",
            offset,
        },
    );
    image.truncate(offset + 7);
    check(&image, NsfError::TruncatedChunkHeader { offset });
    image.truncate(offset);
    chunk(&mut image, b"INFO", &[]);
    check(
        &image,
        NsfError::DuplicateChunk {
            id: *b"INFO",
            offset,
        },
    );
    image.truncate(offset);
    chunk(&mut image, b"NEND", &[]);
    check(&image, NsfError::MissingChunk(*b"DATA"));
    image.truncate(offset);
    chunk(&mut image, b"DATA", &[0x60]);
    check(&image, NsfError::MissingChunk(*b"NEND"));
    let after_data = image.len();
    chunk(&mut image, b"tlbl", b"unterminated");
    check(
        &image,
        NsfError::MalformedChunk {
            id: *b"tlbl",
            offset: after_data,
        },
    );
    image.truncate(after_data);
    chunk(&mut image, b"plst", &[2]);
    chunk(&mut image, b"NEND", &[]);
    check(&image, NsfError::OutOfBounds { field: "playlist" });

    let mut image = nsf();
    image[125] = 1;
    chunk(&mut image, b"INFO", &[]);
    check(
        &image,
        NsfError::ForbiddenChunk {
            id: *b"INFO",
            offset: 129,
        },
    );
    count
}

fn chunk_features(root: &Path) {
    let mut image = nsfe();
    for (id, data) in [
        (b"DATA", &[0x60][..]),
        (b"BANK", &[0, 0]),
        (b"RATE", &[0, 0, 0x20, 0x4e]),
        (b"NSF2", &[0x70]),
        (b"regn", &[5, 2]),
        (b"VRC7", &[1]),
        (b"mixe", &[7, 0x7e, 0xff, 42, 0x00, 0x80]),
        (b"auth", b"Game\0Artist\0Copyright\0Ripper\0"),
        (b"tlbl", b"First\0\xc3\xa9\0Ignored\0"),
        (b"taut", b"\xe9\0"),
        (b"time", &[0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]),
        (b"fade", &[1, 0, 0, 0]),
        (b"plst", &[1, 0, 1]),
        (b"psfx", &[0, 0]),
        (b"text", b"line one\nline two"),
    ] {
        chunk(&mut image, id, data);
    }
    let first = image.len();
    chunk(&mut image, b"junk", &[9, 8]);
    let second = image.len();
    chunk(&mut image, b"Xtra", &[7]);
    chunk(&mut image, b"NEND", &[0]);
    image.extend(b"ignored trailing bytes");
    let file = no_panic(&image).expect("NSFe edge fixture");
    assert_eq!(file.variant(), FileVariant::Nsfe);
    assert_eq!(file.header().starting_song, 0);
    assert_eq!(file.header().banks, Some([0; 8]));
    assert_eq!(file.header().rates.period_us(Region::Ntsc), 16639);
    assert_eq!(file.header().rates.period_us(Region::Dendy), 20000);
    let features = file.features();
    assert_eq!(features.regions.preferred, Some(Region::Dendy));
    assert!(features.regions.supports(Region::Ntsc) && features.regions.supports(Region::Dendy));
    assert!(!features.regions.supports(Region::Pal));
    assert!(features.irq && features.non_returning_init && features.suppressed_play);
    assert!(features.banked && features.mixe && features.unknown_mandatory_chunks);
    assert_eq!(features.vrc7_variant, Some(Vrc7Variant::Ym2413));
    let m = file.metadata();
    assert_eq!(m.title.as_deref(), Some("Game"));
    assert_eq!(m.ripper.as_deref(), Some("Ripper"));
    assert_eq!(m.track_labels, ["First", "\u{e9}"]);
    assert_eq!(m.track_authors, ["\u{e9}"]);
    assert_eq!(m.times_ms, [0, -1]);
    assert_eq!(m.fades_ms, [1]);
    assert_eq!(m.playlist, Some(&[1, 0, 1][..]));
    assert_eq!(m.sound_effect_tracks, &[0, 0]);
    assert_eq!(m.text.as_deref(), Some("line one\nline two"));
    assert_eq!(m.mix_millibels[&7], -130);
    assert_eq!(m.mix_millibels[&42], i16::MIN);
    assert_eq!(file.chunk_ids().last(), Some(b"NEND"));
    assert_eq!(
        file.unknown_chunks()
            .iter()
            .map(|c| (c.id, c.offset, c.data, c.mandatory))
            .collect::<Vec<_>>(),
        [
            (*b"junk", first, &[9, 8][..], false),
            (*b"Xtra", second, &[7][..], true)
        ]
    );
    assert_eq!(
        file.warnings(),
        [
            NsfWarning::UnknownChunk {
                id: *b"junk",
                offset: first,
                mandatory: false
            },
            NsfWarning::UnknownChunk {
                id: *b"Xtra",
                offset: second,
                mandatory: true
            },
        ]
    );
    fs::write(
        root.join("_local")
            .join("runtime-tests")
            .join("nsf-gen")
            .join("nsfe")
            .join("unknown-chunks.nsfe"),
        image,
    )
    .expect("write unknown-chunk fixture");

    let mut image = nsf();
    image[5] = 2;
    image[124] = 0x80;
    image[125] = 1;
    image[14..19].copy_from_slice(b"Title");
    image[46..52].copy_from_slice(b"Artist");
    let mut vrc7 = [0; 153];
    vrc7[0] = 1;
    vrc7[152] = 0x42;
    chunk(&mut image, b"VRC7", &vrc7);
    chunk(&mut image, b"auth", b"Override\0");
    chunk(&mut image, b"NEND", &[]);
    let file = no_panic(&image).expect("NSF2 required metadata");
    assert!(file.features().mandatory_metadata);
    assert!(!file.features().unknown_mandatory_chunks);
    assert_eq!(file.program(), &[0]);
    assert_eq!(file.metadata().title.as_deref(), Some("Override"));
    assert_eq!(file.metadata().artist.as_deref(), Some("Artist"));
    assert_eq!(
        file.metadata().vrc7.as_ref().expect("patches").patches,
        &vrc7[1..]
    );
}

fn main() -> ExitCode {
    let root = nsfplay::repo_root();
    fetched(&root);
    let rejected = malformed();
    conversions(&root);
    chunk_features(&root);
    println!(
        "PASS: {} example headers, {} audio-test headers, {} real-world chip/PAL headers, {} NSFe conversions with exact NSFPlay register/PCM comparisons, 2 chunk-edge fixtures, {rejected} typed rejections",
        EXAMPLES.len(), AUDIO_TESTS.len(), CHIP_FILES.len(), EXAMPLES.len(),
    );
    ExitCode::SUCCESS
}
