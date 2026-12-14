use flutz_app::memory_runtime::{self, MemoryDomain};

#[cfg(feature = "jemalloc-memory")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() {
    let summary_only = std::env::args().any(|arg| arg == "--summary");
    memory_runtime::initialize_from_env(true);
    check_scoped_arenas();
    check_seek_cancellation();
    check_soundfont_workers();

    for domain in MemoryDomain::ALL {
        let _guard = memory_runtime::bind_current_thread(domain);
        let mut buffers = Vec::with_capacity(16);
        for index in 0..16usize {
            buffers.push(vec![index as u8; 4096]);
        }
    }

    memory_runtime::decay_all_idle_domains();
    memory_runtime::purge_domain(MemoryDomain::FileLoad);
    memory_runtime::purge_domain(MemoryDomain::PlaybackLoad);
    let snapshot = memory_runtime::snapshot_after_maintenance(false);

    println!("memory_runtime_probe: ok");
    println!("allocator={}", snapshot.allocator);
    println!("enabled={}", snapshot.enabled);
    println!("stats_available={}", snapshot.totals.available);
    println!("allocated_bytes={}", snapshot.totals.allocated_bytes);
    println!("active_bytes={}", snapshot.totals.active_bytes);
    println!("resident_bytes={}", snapshot.totals.resident_bytes);
    println!("retained_bytes={}", snapshot.totals.retained_bytes);
    println!("domain_count={}", snapshot.domains.len());
    for domain in &snapshot.domains {
        println!(
            "domain.{}.arena={}",
            domain.name,
            domain
                .arena
                .map_or_else(|| "none".to_owned(), |arena| arena.to_string())
        );
        println!("domain.{}.bind_count={}", domain.name, domain.bind_count);
        println!("domain.{}.decay_count={}", domain.name, domain.decay_count);
        println!("domain.{}.purge_count={}", domain.name, domain.purge_count);
    }
    assert!(
        snapshot.errors.is_empty(),
        "allocator errors: {:?}",
        snapshot.errors
    );
    if !summary_only {
        println!("json={}", snapshot.to_json());
    }
}

fn check_scoped_arenas() {
    use flutz_app::allocation_trace::{AllocationScope, AllocationScopeGuard};

    let before = memory_runtime::snapshot();
    {
        let _scope = AllocationScopeGuard::enter(AllocationScope::AppUpdate);
        assert_bound_to(MemoryDomain::App);
        {
            let _nested = AllocationScopeGuard::enter(AllocationScope::Ui);
            assert_bound_to(MemoryDomain::Ui);
        }
        assert_bound_to(MemoryDomain::App);
    }
    let after = memory_runtime::snapshot();
    for domain in [MemoryDomain::App, MemoryDomain::Ui] {
        let binds = |snapshot: &memory_runtime::MemoryRuntimeSnapshot| {
            snapshot
                .domains
                .iter()
                .find(|entry| entry.name == domain.label())
                .unwrap()
                .bind_count
        };
        assert!(
            binds(&after) > binds(&before),
            "{domain} scope did not bind"
        );
    }
    let purges = |snapshot: &memory_runtime::MemoryRuntimeSnapshot| {
        snapshot
            .domains
            .iter()
            .find(|entry| entry.name == MemoryDomain::ChiptuneAnalysis.label())
            .unwrap()
            .purge_count
    };
    {
        let _worker = memory_runtime::bind_worker_thread(MemoryDomain::ChiptuneAnalysis);
        let scratch = vec![1u8; 2 << 20];
        std::hint::black_box(&scratch);
        drop(scratch);
    }
    let released = memory_runtime::snapshot();
    assert!(
        purges(&released) > purges(&after),
        "worker completion did not release its arena"
    );
    assert!(
        released.errors.is_empty(),
        "allocator errors: {:?}",
        released.errors
    );
    println!("scope_binding=ok nested_restore=ok worker_release=ok");
}

fn assert_bound_to(domain: MemoryDomain) {
    #[cfg(feature = "jemalloc-memory")]
    {
        let expected = memory_runtime::snapshot()
            .domains
            .iter()
            .find(|entry| entry.name == domain.label())
            .unwrap()
            .arena
            .unwrap();
        let actual: u32 = unsafe { tikv_jemalloc_ctl::raw::read(b"thread.arena\0") }.unwrap();
        assert_eq!(
            actual as usize, expected,
            "{domain} did not bind the allocator"
        );
        for size in [64, 1 << 20] {
            let bytes = vec![1u8; size];
            let mut pointer = bytes.as_ptr() as *mut std::ffi::c_void;
            let mut arena = 0u32;
            let mut length = std::mem::size_of_val(&arena);
            let error = unsafe {
                tikv_jemalloc_sys::mallctl(
                    b"arenas.lookup\0".as_ptr().cast(),
                    (&mut arena as *mut u32).cast(),
                    &mut length,
                    (&mut pointer as *mut *mut std::ffi::c_void).cast(),
                    std::mem::size_of_val(&pointer),
                )
            };
            assert_eq!(error, 0, "could not identify allocation arena");
            assert_eq!(
                arena as usize, expected,
                "{size}-byte allocation bypassed {domain}"
            );
        }
    }
    #[cfg(not(feature = "jemalloc-memory"))]
    let _ = domain;
}

fn check_seek_cancellation() {
    use flutz_chiptune::{ChiptuneEngine, ChiptuneMemoryHooks, EngineOptions};
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    let counts = || {
        let snapshot = memory_runtime::snapshot();
        let domain = snapshot
            .domains
            .iter()
            .find(|domain| domain.name == MemoryDomain::ChiptuneSeek.label())
            .unwrap();
        (domain.bind_count, domain.purge_count)
    };
    let mut source = vec![0u8; 129];
    source[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    source[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x00, 0x80]);
    source[128] = 0x60;
    let hooks = ChiptuneMemoryHooks {
        analysis: Some(Arc::new(|| {
            Box::new(memory_runtime::bind_worker_thread(
                MemoryDomain::ChiptuneAnalysis,
            ))
        })),
        seek: Some(Arc::new(|| {
            Box::new(memory_runtime::bind_worker_thread(
                MemoryDomain::ChiptuneSeek,
            ))
        })),
    };
    let mut engine =
        ChiptuneEngine::open_with_memory_hooks(source, EngineOptions::new(48_000), hooks)
            .expect("open generated NSF");
    let before = counts();
    let deadline = Instant::now() + Duration::from_secs(5);
    engine.seek_to_play_tick(10_000_000);
    while counts().0 == before.0 {
        assert!(Instant::now() < deadline, "first seek worker did not start");
        thread::sleep(Duration::from_millis(5));
    }
    engine.seek_to_play_tick(1);
    engine.wait_for_seek().expect("replacement seek completes");
    while counts().1 < before.1 + 2 {
        assert!(
            Instant::now() < deadline,
            "superseded seek did not release its memory"
        );
        thread::sleep(Duration::from_millis(5));
    }
    println!("superseded_seek_cancelled=ok seek_arenas_released=ok");
}

fn check_soundfont_workers() {
    use flutz_synth::{
        SoundFontBytes, SoundFontRuntimeCache, SoundFontSubsetBytes, SoundFontSubsetSampleRange,
    };
    use std::{fs, path::Path, sync::Arc};

    let counts = || {
        let snapshot = memory_runtime::snapshot();
        let domain = snapshot
            .domains
            .iter()
            .find(|domain| domain.name == MemoryDomain::SoundFontDecode.label())
            .unwrap();
        (domain.bind_count, domain.purge_count)
    };
    let bytes = fs::read(Path::new("soundfonts").join("TimGM6mb.sf2"))
        .expect("read bundled probe SoundFont");
    let mut cache = SoundFontRuntimeCache::default();
    cache.set_worker_memory_binder(Some(Arc::new(|| {
        let guard = memory_runtime::bind_worker_thread(MemoryDomain::SoundFontDecode);
        assert_bound_to(MemoryDomain::SoundFontDecode);
        Box::new(guard)
    })));
    let before = counts();
    let loaded = cache
        .load_soundfonts_parallel(vec![SoundFontBytes::from_dat_entry(
            "probe",
            "probe",
            bytes.clone(),
            Vec::new(),
        )])
        .expect("full SoundFont parse");
    let font = &loaded[0].sound_font;
    let preset = font.get_presets().first().expect("SoundFont has a preset");
    let closure = font.closure_for_preset(preset.get_bank_number(), preset.get_patch_number());
    let ranges = closure
        .sample_ids
        .iter()
        .map(|&sample_id| {
            let header = &font.get_sample_headers()[sample_id];
            SoundFontSubsetSampleRange {
                sample_id,
                samples: font.get_wave_data()
                    [header.get_start() as usize..header.get_end() as usize]
                    .to_vec(),
            }
        })
        .collect();
    cache
        .load_subset_soundfont(SoundFontSubsetBytes::from_dat_entry(
            "probe",
            "probe",
            bytes,
            Vec::new(),
            "first-preset",
            closure,
            ranges,
        ))
        .expect("subset SoundFont parse");
    let after = counts();
    assert!(
        after.0 >= before.0 + 2,
        "full/subset workers were not bound"
    );
    assert!(
        after.1 >= before.1 + 2,
        "full/subset workers did not release scratch"
    );
    println!("full_and_subset_soundfont_workers=ok");
}
