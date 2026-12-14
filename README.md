# flutzPlayer

**Play your music. Make it sound the way you want.**

flutzPlayer is a desktop music player for Windows and Linux that brings everyday audio, MIDI, and NES chiptunes into the same playlist. Play a favorite FLAC, give an old MIDI file a new sound, or remix the individual channels of an NES soundtrack. When you find a mix or loop you like, save it with the song without changing the original file.

[Download flutzPlayer](https://github.com/cmykflutterby/flutzPlayer/releases)

![flutzPlayer desktop player](docs/flutzPlayer-screen-1.png)

## What makes flutzPlayer different?

- **Give MIDI files your own sound.** Layer multiple SoundFonts (instrument sound sets) in the same song. Try a retro game sound, a General MIDI set, or a blend of your own. Adjust levels, panning, effects, and EQ for individual instruments and the overall mix.
- **Play NES soundtracks two ways.** Use **Authentic** mode for the sound of the original hardware, or **Enhanced** mode to mix individual chip channels with volume, panning, and effects. Jump between songs inside an NSF or NSFe file without opening a new file.
- **Loop the part you came to hear.** Set your own loop points in MIDI or audio, or let flutzPlayer suggest loop points in a recording and audition the results. Repeat a section a set number of times or keep it going until you stop.
- **Shape the sound of your recordings.** Use parametric EQ to adjust specific frequencies for a single song or set a default that suits your speakers or headphones.
- **Keep the original.** Save a flutzPlayer file with the original MIDI, chiptune, or recording inside, along with your playback settings. Reopen it later without rebuilding your mix or re-encoding the source.
- **Build playlists across formats.** Queue recordings, MIDI, and chiptunes together, save playlists for later, shuffle tracks, and follow the music with a live spectrum display.

![flutzPlayer with the mixer and master controls open](docs/flutzPlayer-screen-2.png)

## Supported formats

Open the original files directly. The flutzPlayer formats in the last column are optional: use them when you want to save playback settings with the track.

| What you can play | Original files | With saved settings |
| --- | --- | --- |
| Standard MIDI | `.mid`, `.midi` | `.fmid` |
| NES chiptunes | `.nsf`, `.nsfe` | `.fns` |
| MP3 | `.mp3` | `.fmp3` |
| FLAC | `.flac` | `.fflac` |
| Ogg Vorbis | `.ogg` | `.fogg` |
| Opus | `.opus` | `.fopus` |
| WAV | `.wav` | `.fwav` |
| AIFF | `.aiff`, `.aif` | `.faiff` |
| AAC (standalone or in M4A/MP4) | `.aac`, `.m4a`, `.mp4` | `.faac`, `.fm4a` |

Saved flutzPlayer playlists use `.fplist`.

![Another view of flutzPlayer's mixer and master controls](docs/flutzPlayer-screen-3.png)

## Get started

1. Pick a full **Windows** or **Linux** download from the [Releases page](https://github.com/cmykflutterby/flutzPlayer/releases). Choose the package without `nodat` in its name to get the included SoundFonts.
2. Extract the package to a folder you can write to, and keep the included `data` folder next to the player. On Windows, open `flutzplayer.exe`. On Linux, launch the AppImage or the `flutzplayer` executable, depending on the package you chose.
3. Use **Open** to play a file. Try a different SoundFont on a MIDI track, or find a favorite loop in a recording. Use **Save As** to keep your settings with the song.

[Developer build guide and SoundFont credits](build/README.md) · [License](LICENSE.md)
