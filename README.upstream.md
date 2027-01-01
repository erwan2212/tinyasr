# tinyasr (local fork)

This is a **local fork** of [dkaraush/tinyasr](https://github.com/dkaraush/tinyasr),
a lightweight speech-recognition library (quantized INT4 Zipformer models, 75
languages). All modifications below stay local — nothing is pushed upstream.

## What was changed vs upstream

- `src/model.rs`: kept the local `best()` fix (hypotheses that emitted no
  tokens are filtered) and added optional debug logging
  (`TINYASR_DEBUG_BEAM=1`, `TINYASR_DEBUG_BEAM_FRAMES=1`), merged with
  upstream's `lost_text` greedy-fallback logic.
- `cli/`: the command-line tools below (upstream has no CLI binaries).
- `models/*.tzf.gz` are **not** tracked in git (they are large binaries,
  ~30–40 MB each). Download them separately from the
  [HuggingFace collection](https://huggingface.co/TelegramMessenger/TinyASR)
  and drop them into `models/`.

## tinyasr-cli

`cli/target/release/tinyasr-cli.exe` — transcribes a WAV file (16 kHz mono,
16-bit PCM) to text.

```
cli/target/release/tinyasr-cli.exe -m models/en-es-it-pt.tzf.gz -l en -o transcript.txt input.wav
```

Options:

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

## tinyasr-capture

`cli/target/release/tinyasr-capture.exe` — records audio to a WAV file that
`tinyasr-cli` transcribes directly. Two sources:

- **microphone** (`--mic`, default)
- **system audio playback** (`--loopback`) — captures whatever is playing on
  the PC, e.g. a YouTube video in Chrome (WASAPI loopback)

```
# list audio devices (note the index of your loopback / mic device)
cli/target/release/tinyasr-capture.exe --list

# record 10 s of what is playing (loopback) on a specific device
cli/target/release/tinyasr-capture.exe --loopback -d 23 -s 10 -o capture.wav

# record 10 s from the microphone
cli/target/release/tinyasr-capture.exe --mic -d 41 -s 10 -o capture.wav

# record until Ctrl+C
cli/target/release/tinyasr-capture.exe --loopback -s 0 -o capture.wav

# then transcribe
cli/target/release/tinyasr-cli.exe -m models/en-es-it-pt.tzf.gz -l en -o transcript.txt capture.wav
```

Options:

| Option | Description |
|---|---|
| `--mic` / `--loopback` | capture source (default: microphone) |
| `--list` | list WASAPI audio devices and exit |
| `-d, --device <n>` | device index from `--list` (default: first enabled device of the wanted kind) |
| `-s, --seconds <n>` | record n seconds; `0` = until Ctrl+C (default 10) |
| `-o, --output <file>` | output WAV (default `capture.wav`) |
| `-r, --rate <n>` | output sample rate (default 16000, what tinyasr expects) |

Notes:

- Loopback captures the mix of **one output device** only — pick the device
  that is actually playing (e.g. your headset, not the built-in speakers).
- DRM-protected content cannot be captured (WASAPI limitation).
- Audio is downmixed to mono and resampled to the output rate automatically.

### External library: BASS

`tinyasr-capture` uses [BASS](https://www.un4seen.com/) (un4seen developments)
with its [BASS WASAPI](https://www.un4seen.com/basswasapi.html) add-on — the
same approach as the [whisper-fpc](https://github.com/erwan2212/whisper-fpc)
project. The DLLs (`bass.dll`, `basswasapi.dll`) must sit next to the
executable:

- download from <https://www.un4seen.com/> (`bass.dll` from the BASS page,
  `basswasapi.dll` from the BASS WASAPI add-on page), or
- take them from the whisper-fpc repository above.

They are loaded dynamically at runtime (`LoadLibrary`), so there are no
build-time dependencies.

## Comparing with whisper-cli

To compare a transcript between tinyasr and Whisper, use the same WAV for
both. Any 16 kHz mono WAV works (for example, extract a clip from the
[LibriSpeech test-clean](https://www.openslr.org/12/) corpus with ffmpeg):

```
ffmpeg -y -i input.flac -ar 16000 -ac 1 input.wav
```

### tinyasr

```
cli/target/release/tinyasr-cli.exe -m models/en-es-it-pt.tzf.gz -l en -o out_tinyasr.txt input.wav
```

### whisper.cpp (whisper-cli)

With the CUDA build (e.g. `whisper-1.9.4-cuda/`):

```
whisper-1.9.4-cuda/whisper-cli.exe -m whisper-1.9.4-cuda/ggml-medium-q5_0.bin -l en -otxt -of out_whisper input.wav
```

Notes:

- `-otxt` is required to write the transcript to `out_whisper.txt`; without
  it the text only goes to stdout.
- Other formats: `-osrt` (subtitles), `-ovtt` (WebVTT), `-ojson` (JSON).

### Reference corpus

For an objective comparison, use LibriSpeech `test-clean`: each utterance has
an original transcript in `test-clean/<speaker>/<chapter>/<speaker>-<chapter>.trans.txt`
(lines `ID TEXT`). Convert the `.flac` files with ffmpeg and diff both
transcripts against the reference.

## Building

```
cd cli && cargo build --release
# binaries: cli/target/release/tinyasr-cli.exe, cli/target/release/tinyasr-capture.exe
```

The upstream library builds with plain `cargo build --release` (see
[INTEGRATION.md](INTEGRATION.md) for the C API and integration guide).