# tinyasr — notes

Local notes for `tinyasr-cli`, `whisper-cli` (CUDA build) and `tinyasr-capture`.

## tinyasr-capture

Binary: `cli/target/release/tinyasr-capture.exe` (next to `tinyasr-cli.exe`).

Records audio from the microphone or the system mix (loopback, e.g. a YouTube
video playing in Chrome) into a WAV file that `tinyasr-cli` transcribes
directly. Uses BASS + BASSWASAPI (WASAPI) — same approach as the whisper-fpc
project. Requires `bass.dll` and `basswasapi.dll` next to the executable.

```bash
# List WASAPI audio devices (find the index of your loopback / mic device)
cli/target/release/tinyasr-capture.exe --list

# Capture what is playing (system mix), 10 seconds, device 23 = Jabra headset
cli/target/release/tinyasr-capture.exe --loopback -d 23 -s 10 -o capture.wav

# Capture the microphone instead
cli/target/release/tinyasr-capture.exe --mic -d 41 -s 10 -o capture.wav

# Record until Ctrl+C
cli/target/release/tinyasr-capture.exe --loopback -d 23 -s 0 -o capture.wav

# Then transcribe
cd cli/target/release && ./tinyasr-capture.exe --loopback -d 23 -s 10 -o capture.wav && \
  ./tinyasr-cli.exe -m ../../tinyasr/models/en-es-it-pt.tzf.gz -l en -o transcript.txt capture.wav
```

Options:

- `--mic` / `--loopback`  capture source (default: microphone)
- `--list`                list WASAPI devices and exit
- `-d, --device N`        device index (from `--list`); default: first enabled device of the wanted kind
- `-s, --seconds N`       record N seconds (0 = until Ctrl+C, default 10)
- `-o, --output F`        output WAV (default `capture.wav`)
- `-r, --rate N`          output sample rate (default 16000, what tinyasr expects)

Notes:

- Loopback captures the mix of one output device only — pick the device that is
  actually playing (e.g. the Jabra headset, not the Realtek speakers).
- DRM-protected content cannot be captured (WASAPI limitation).
- The capture is downmixed to mono and resampled to 16 kHz automatically.

## tinyasr-cli

Binary: `cli/target/release/tinyasr-cli.exe`

### Audio formats

`tinyasr-cli.exe` transcribes more than WAV: thanks to BASS it also reads
**MP3, FLAC, OGG, AIFF, MP1/MP2, AAC, M4A and MP4** (the video track of MP4 is
ignored). WAV keeps using the built-in reader, so WAV-only use needs no DLLs;
the other formats need `bass.dll`, `bassmix.dll` (and `bass_aac.dll` for
AAC/M4A/MP4) next to the executable.

WAV files are read by the built-in reader (no DLLs needed). Other formats —
MP3, FLAC, OGG, AIFF, MP1/MP2, and AAC/M4A/MP4 — are decoded via BASS, the same
approach as the whisper-fpc project: `BASS_StreamCreateFile` decodes the file,
then a BASSmix mixer forced to 16 kHz mono float resamples and down-mixes
(`BASS_ChannelGetData` drains it). Requires these DLLs next to the executable
(copied from `D:\benchmark\whisper-fpc`):

- `bass.dll` — core decoder (also used by tinyasr-capture)
- `bassmix.dll` — 16 kHz mono resampler/down-mixer
- `bass_aac.dll` — AAC/M4A/MP4 (only needed for those formats)

```bash
# FLAC straight from LibriSpeech (run from D:\tinyasr)
tinyasr/cli/target/release/tinyasr-cli.exe -m tinyasr/models/en-es-it-pt.tzf.gz -l en \
  LibriSpeech/test-clean/1089/134686/1089-134686-0000.flac

# MP4 video (AAC audio) — the video track is ignored
tinyasr/cli/target/release/tinyasr-cli.exe -m tinyasr/models/en-es-it-pt.tzf.gz -l en some_video.mp4
```

## Reference audio (benchmark)

LibriSpeech `test-clean` (from OpenSLR / huggingface `openslr/librispeech_asr`):

- Audio: `LibriSpeech/test-clean/<speaker>/<chapter>/<utterance>.flac` (2620 files)
- Original transcripts: `LibriSpeech/test-clean/<speaker>/<chapter>/<speaker>-<chapter>.trans.txt`
  (one file per chapter, lines `ID UTTERANCE TEXT`)

The tinyasr CLI reads FLAC directly now (via BASS), so no conversion is needed:

```
tinyasr/cli/target/release/tinyasr-cli.exe -m tinyasr/models/en-es-it-pt.tzf.gz -l en \
  LibriSpeech/test-clean/1089/134686/1089-134686-0000.flac
```

```
cli/target/release/tinyasr-cli.exe ^
  -m tinyasr/models/en-es-it-pt.tzf.gz ^
  -l en ^
  -o ref_tinyasr.txt ^
  ref_1089.wav
```

Options used:

- `-m, --model`   recognizer model (.tzf/.tzf.gz) — `en-es-it-pt.tzf.gz`
- `-l, --lang`    language code (required unless `--auto`)
- `-o, --output`  write transcript to file
- `--beam <n>`    beam width (default 4, 1 = fastest)
- `--srt`         SubRip subtitles output
- `--json`        JSON output with word timestamps

## whisper-cli (1.9.4-cuda)

Binary: `whisper-1.9.4-cuda/whisper-cli.exe`, model `whisper-1.9.4-cuda/ggml-medium-q5_0.bin`

```
whisper-1.9.4-cuda/whisper-cli.exe ^
  -m whisper-1.9.4-cuda/ggml-medium-q5_0.bin ^
  -l en ^
  -otxt ^
  -of ref_whisper ^
  ref_1089.wav
```

Notes:

- `-otxt` writes `<of>.txt`; without it, output only goes to stdout.
- `-of ref_whisper` produces `ref_whisper.txt`.
- Other output formats: `-osrt` (subtitles), `-ovtt` (WebVTT), `-ojson` (JSON).