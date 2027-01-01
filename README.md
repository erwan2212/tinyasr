# tinyasr — notes

Local notes for `tinyasr-cli`, `tinyasr-capture`, the web demo and the
`whisper-cli` comparison.

This is a **local fork** of [dkaraush/tinyasr](https://github.com/dkaraush/tinyasr),
a lightweight speech-recognition library (quantized INT4 Zipformer models, 75
languages). All modifications stay local — nothing is pushed upstream. The
original upstream readme is kept as [README.upstream.md](README.upstream.md).

**▶ Live demo: <https://erwan2212.github.io/tinyasr/>** — speech recognition
running in the browser (WebAssembly), no audio leaves the device. See
[Web demo](#web-demo) below.

## What was changed vs upstream

- `src/model.rs`: kept the local `best()` fix (hypotheses that emitted no
  tokens are filtered) and added optional debug logging
  (`TINYASR_DEBUG_BEAM=1`, `TINYASR_DEBUG_BEAM_FRAMES=1`), merged with
  upstream's `lost_text` greedy-fallback logic.
- `cli/`: the command-line tools below (upstream has no CLI binaries).
- `web/`: the browser demo, extended with loopback capture (see below).
- `models/*.tzf.gz` are **not** tracked in git (they are large binaries,
  ~30–40 MB each). Download them separately from the
  [HuggingFace collection](https://huggingface.co/TelegramMessenger/TinyASR)
  and drop them into `models/`.

## Web demo

The demo page is published from the `gh-pages` branch of this repo at
<https://erwan2212.github.io/tinyasr/> — just the page, its service worker
and the `.wasm` builds (~5 MB); the models download on first use from the
[HuggingFace collection](https://huggingface.co/TelegramMessenger/TinyASR)
(CORS-enabled), so nothing large is committed. Rebuild the `.wasm` files with
`web/build.sh` and copy them (plus `index.html`, `sw.js`) to `gh-pages` after
changes.

Beyond the upstream demo page, `web/index.html` adds:

- **Loopback capture** — a “🔊 Capture playing audio…” option next to the
  microphone: `getDisplayMedia({ audio: true })` captures the audio of a
  shared browser tab or screen (Chrome fires the share dialog; the user ticks
  “Share tab audio” / “Share system audio”). The shared audio is decoded
  in-page (`MediaRecorder` → `decodeAudioData`, whole-blob re-decode per
  timeslice, only new samples posted) and resampled to 16 kHz mono, feeding
  the same live-recognition pipeline as the microphone. Falls back to the
  microphone when the share has no audio track.
- **Models from HuggingFace** instead of a same-repo `models/` directory
  (`?models=<url>` overrides for local/offline testing).
- **Clearer UI**: three source cards (transcribe a file / record microphone /
  capture playing audio), and a “Save audio” button under the transcript,
  enabled only once there is audio to save.

Threaded recognition still works on GitHub Pages via the `sw.js` service
worker, which adds the COOP/COEP headers the static host cannot send (the
page reloads once on first visit; without service workers it falls back to
one thread).

## tinyasr-cli

Binary: `cli/target/release/tinyasr-cli.exe`

Transcribes audio to text. Options:

| Option | Description |
|---|---|
| `-m, --model <path>` | recognizer model (`.tzf` or `.tzf.gz`) — **required** |
| `-l, --lang <code>` | language code, e.g. `en`, `fr`, `de` (required unless `--auto`) |
| `--auto` | automatic language detection |
| `--lid` | spoken language identification pass |
| `-o, --output <file>` | write the transcript to a file |
| `--beam <n>` | beam width (default 4; 1 = fastest/greedy) |
| `--threads <n>` | worker threads |
| `--vad` | enable Silero VAD |
| `--para` | paragraph splitting for long text |
| `--json` | JSON output with word timestamps |
| `--srt` | SubRip subtitle output |
| `--list-langs` | list supported languages and exit |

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
# WAV (run from D:\tinyasr)
cli/target/release/tinyasr-cli.exe -m tinyasr/models/en-es-it-pt.tzf.gz -l en -o ref_tinyasr.txt ref_1089.wav

# FLAC straight from LibriSpeech
tinyasr/cli/target/release/tinyasr-cli.exe -m tinyasr/models/en-es-it-pt.tzf.gz -l en \
  LibriSpeech/test-clean/1089/134686/1089-134686-0000.flac

# MP4 video (AAC audio) — the video track is ignored
tinyasr/cli/target/release/tinyasr-cli.exe -m tinyasr/models/en-es-it-pt.tzf.gz -l en some_video.mp4
```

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

External library: BASS — `tinyasr-capture` uses
[BASS](https://www.un4seen.com/) (un4seen developments) with its
[BASS WASAPI](https://www.un4seen.com/basswasapi.html) add-on; the DLLs
(`bass.dll`, `basswasapi.dll`) must sit next to the executable. Download them
from <https://www.un4seen.com/>, or take them from the
[whisper-fpc](https://github.com/erwan2212/whisper-fpc) repository. They are
loaded dynamically at runtime (`LoadLibrary`), so there are no build-time
dependencies.

## tinyasr-chat

Binary: `cli/target/release/tinyasr-chat.exe` (next to `tinyasr-cli.exe`).

Talk to a local llama-server over your voice: captures the microphone (or the
system mix / loopback), transcribes live with the tinyasr library, and sends
each **finished sentence** — detected at the end of a turn (the model's
end-of-turn head, a ~0.75 s pause, or 3 s of silence) — to the server's
`/v1/chat/completions` endpoint, printing the reply as soon as it arrives.
Conversation history is kept (system prompt + last turns), so the model sees
the chat, not isolated sentences. Capture keeps running while the server is
thinking; Ctrl+C stops.

```bash
# Chat over the microphone with a llama-server on the LAN
tinyasr/cli/target/release/tinyasr-chat.exe \
  -m tinyasr/models/en-es-it-pt.tzf.gz -l en \
  --server http://192.168.1.238:8081

# With a system prompt and a specific device
 tinyasr-chat.exe -m <model> -l en --server http://192.168.1.238:8081 \
  --system "You are a concise assistant. Answer briefly." -d 41

# Transcribe only (no sending) — useful to check the mic/device first
tinyasr-chat.exe -m <model> -l en --server http://x:8081 --no-send
```

Options: `-m/--model` (required), `-l/--lang` (default `en`), `--server` (required,
`http://host:port`), `--api-key` (sent as `Authorization: Bearer <key>` on every request —
for llama-server started with `--api-key` / `--api-key-file`), `--no-tools` (disable sending
the server's built-in tools), `--model-name` (llama-server model name sent in the request; if unset,
the first model served by the server is used automatically — llama.cpp's model router rejects
requests without an explicit model, so the field is never omitted; the ASR model is never used
as this name), `--mic`/`--loopback`,
`--list-devices` (list audio devices), `--list-server-models` (list models the
llama server serves, via `/v1/models`),
`-d/--device` (device index; by default an enabled microphone is picked automatically), `--system`,
`--max-history` (default 20), `--no-send`, `--beam`, `--threads`, `-h/--help`.

Requires `bass.dll` and `basswasapi.dll` next to the executable (same as
tinyasr-capture). The recognizer model needs `silero_vad.onnx`(.gz) beside it
(same as tinyasr-cli).

## Reference audio (benchmark)

LibriSpeech `test-clean` (from OpenSLR / huggingface `openslr/librispeech_asr`):

- Audio: `LibriSpeech/test-clean/<speaker>/<chapter>/<utterance>.flac` (2620 files)
- Original transcripts: `LibriSpeech/test-clean/<speaker>/<chapter>/<speaker>-<chapter>.trans.txt`
  (one file per chapter, lines `ID UTTERANCE TEXT`)

The tinyasr CLI reads FLAC directly now (via BASS), so no conversion is
needed. For the whisper-cli comparison (WAV only) convert first with ffmpeg:
`ffmpeg -y -i input.flac -ar 16000 -ac 1 input.wav`.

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

## Building

```
cd cli && cargo build --release
# binaries: cli/target/release/tinyasr-cli.exe, cli/target/release/tinyasr-capture.exe
```

The upstream library builds with plain `cargo build --release` (see
[INTEGRATION.md](INTEGRATION.md) for the C API and integration guide).