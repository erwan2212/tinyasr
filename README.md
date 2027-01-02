# tinyasr: command-line tools and web demo

This repository is a fork of **[dkaraush/tinyasr](https://github.com/dkaraush/tinyasr)**, a lightweight on-device speech-recognition library (quantized INT4 Zipformer models, 75 languages). The library is upstream’s work; this fork adds three command-line tools and extends the browser demo.

**▶ Live demo: <https://erwan2212.github.io/tinyasr/>**

| Tool | Purpose | Windows | Linux |
|---|---|---|---|
| `tinyasr-cli` | transcribe audio or video files | yes | yes |
| `tinyasr-capture` | record the microphone or system audio to WAV | yes | no (WASAPI) |
| `tinyasr-chat` | talk to a llama-server by voice | yes | no |

## Contents

- [Quick start](#quick-start)
- [Speech recognition -> TTS](#speech-recognition---tts)
- [tinyasr-cli](#tinyasr-cli)
- [tinyasr-capture](#tinyasr-capture)
- [tinyasr-chat](#tinyasr-chat)
- [Web demo](#web-demo)
- [Comparison with Whisper](#comparison-with-whisper)
- [Differences from upstream](#differences-from-upstream)

## Quick start

### Build

A recent stable Rust is required (1.85 is too old).

```bash
cd cli
cargo build --release          # Windows: all three tools
# Linux (with the port): cargo build --release --bin tinyasr-cli
```

Binaries are written to `cli/target/release/`. To use the library itself, see [INTEGRATION.md](INTEGRATION.md).

### Models

Models are not tracked in this fork. Download them from [HuggingFace](https://huggingface.co/TelegramMessenger/TinyASR) into `models/`:

| File | Needed for |
|---|---|
| a recognizer, e.g. `en-es-it-pt.tzf.gz` or `fr-de.tzf.gz` | always |
| `silero_vad.onnx.gz` (same folder as the recognizer) | always |
| `tinylid.bin.gz` | `--auto` language detection |
| `tinypar.tpar.gz` | paragraph splitting (`--para`) |

### BASS libraries

The tools load [BASS](https://www.un4seen.com/) at run time. Put the libraries next to the executables. BASS is free for non-commercial use only.

| Tool | Windows | Linux |
|---|---|---|
| `tinyasr-cli`, WAV input | none | none |
| `tinyasr-cli`, other formats | `bass.dll`, `bassmix.dll` (`bass_aac.dll` for AAC/M4A/MP4, `bassflac.dll` for FLAC) | `libbass.so`, `libbassmix.so` (`libbass_aac.so` for AAC/M4A/MP4, `libbassflac.so` for FLAC) |
| `tinyasr-capture`, `tinyasr-chat` | `bass.dll`, `basswasapi.dll` | not supported |

The examples below run from the repository root, in a bash shell such as Git Bash.

## Speech recognition -> TTS

`tinyasr-cli` output can be piped straight into a text-to-speech tool to
transcribe an audio file and immediately speak it back. The TTS side is
`say.py` in this repository (Supertonic 3 via sherpa-onnx); the model goes
in `../sherpa-onnx-supertonic-3-tts-int8-2026-05-11/`, next to this folder.

TTS setup (run from `..`, the folder that contains this repository):

```
pip install sherpa-onnx sounddevice soundfile
curl -LO https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2
tar xf sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2
```

Then, from the repository root:

```bash
CLI=cli/target/release/tinyasr-cli

# audio file -> text -> voice
$CLI -m models/en-es-it-pt.tzf.gz -l en ref_1089.wav | python say.py

# write to a WAV file instead of playing
$CLI -m models/en-es-it-pt.tzf.gz -l en ref_1089.wav | python say.py --wav out.wav

# another voice
python say.py --voice 3   # after echoing text into it
```

- `say.py` reads stdin line by line, speaks each line, and loads the
  Supertonic model once for the whole stream. It decodes UTF-8, falling back
  to the Windows console code page for `cmd.exe` pipes.
- `say.py` options: `--lang` (TTS language, default `en`), `--voice` (0–9),
  `--speed`, `--steps` (more = better but slower), `--wav FILE` to write WAV
  output instead of playing through the speakers, `--ack` (print `done`
  after each line — used by `tinyasr-chat --tts-cmd`).

### Batch scripts (Windows)

`transcribe.bat` and `speak.bat` wrap the pipeline for `cmd.exe`. Run them
from this folder:

```bat
rem transcribe an audio file to speech.txt
transcribe.bat speech.wav

rem transcribe, then speak the result aloud
speak.bat speech.wav

rem speak a fixed sentence in English, French or Italian
say-en.bat
say-fr.bat
say-it.bat
```

The `say-*.bat` scripts read their sentence from `sentence-en.txt`,
`sentence-fr.txt` or `sentence-it.txt` (UTF-8), so accented characters work
regardless of the console code page. Edit those files to change the sentence.

### Speak chat replies (`tinyasr-chat --tts-cmd`)

`tinyasr-chat` can speak each reply through a long-lived TTS process. The
process gets one line of text on stdin per reply and prints one line on
stdout when it has finished — exactly `say.py --ack`:

```bash
CHAT=cli/target/release/tinyasr-chat.exe

$CHAT -m models/en-es-it-pt.tzf.gz -l en --server http://localhost:8081 \
  --no-tools --tts-cmd "python say.py --lang en --ack"
```

- While the TTS plays, captured audio is zeroed, so the assistant does not
  hear and answer itself. You cannot interrupt a reply by talking over it.
- The `--tts-cmd` string runs through `cmd /C` on Windows, `sh -c`
  elsewhere; adjust the path to wherever `say.py` and the model are.
- If the TTS process dies, the chat continues without voice.

## tinyasr-cli

```
tinyasr-cli [options] <audio>
```

WAV files are read directly. MP3, FLAC, OGG, AIFF, AAC, M4A and MP4 are decoded through BASS and resampled to 16 kHz mono. For MP4, only the audio track is used. FLAC and AAC/M4A/MP4 need the optional plugins listed in [BASS libraries](#bass-libraries) next to the executable; other formats need no plugin.

| Option | Description |
|---|---|
| `-m, --model <path>` | recognizer model (`.tzf` or `.tzf.gz`), **required** |
| `-l, --lang <code>` | language code (`en`, `fr`, …), required unless `--auto` |
| `--auto` | detect the language with tinylid |
| `--lid <path>` | tinylid model (default: beside the recognizer) |
| `--vad <path>` | Silero VAD model (default: beside the recognizer) |
| `--para <path>` | paragraph model |
| `--context <a,b,c>` | phrases to favour (names, jargon) |
| `--beam <n>` | beam width, default 4 (1 = fastest) |
| `--threads <n>` | worker threads (default: all cores) |
| `--json` | JSON with word timestamps |
| `--srt` | SubRip subtitles |
| `-o, --output <file>` | write to a file instead of stdout |
| `--list-langs` | list the model’s languages and exit |
| `-h, --help` | help |

```bash
CLI=cli/target/release/tinyasr-cli      # add .exe outside Git Bash

$CLI -m models/en-es-it-pt.tzf.gz -l en speech.wav
$CLI -m models/en-es-it-pt.tzf.gz -l en -o transcript.txt interview.mp3
$CLI -m models/en-es-it-pt.tzf.gz -l en --srt -o video.srt video.mp4
$CLI -m models/en-es-it-pt.tzf.gz --auto --json speech.flac
$CLI -m models/en-es-it-pt.tzf.gz -l en --context "tinyasr,Zipformer" talk.wav
```

## tinyasr-capture

Records the microphone, or the system mix (loopback), to a WAV file ready for `tinyasr-cli`. Windows only.

| Option | Description |
|---|---|
| `--mic` / `--loopback` | source (default: microphone) |
| `--list` | list WASAPI devices and exit |
| `-d, --device <n>` | device index from `--list` |
| `-s, --seconds <n>` | duration, default 10 (0 = until Ctrl+C) |
| `-o, --output <file>` | output WAV, default `capture.wav` |
| `-r, --rate <n>` | sample rate, default 16000 |

```bash
CAP=cli/target/release/tinyasr-capture.exe

$CAP --list                                   # find your device index
$CAP --mic -s 10 -o mic.wav                   # 10 s from the microphone
$CAP --loopback -d 23 -s 0 -o meeting.wav     # system audio until Ctrl+C

# record, then transcribe
$CAP --loopback -d 23 -s 30 -o capture.wav &&
  cli/target/release/tinyasr-cli.exe -m models/en-es-it-pt.tzf.gz -l en capture.wav

# record, transcribe, then speak the result back (TTS)
$CAP --mic -s 10 -o capture.wav &&
  cli/target/release/tinyasr-cli.exe -m models/en-es-it-pt.tzf.gz -l en capture.wav |
  python say.py
```

Device numbers differ between machines (23 is only an example). Loopback records **one** output device, so pick the one that is playing. DRM-protected audio may not be captured.

## tinyasr-chat

Transcribes the microphone (or loopback) live and sends each finished sentence to a [llama.cpp](https://github.com/ggml-org/llama.cpp) server (`/v1/chat/completions`). A sentence ends at the model’s end-of-turn signal or after a pause. Replies are printed and the conversation history is kept. Ctrl+C stops. Windows only.

> **⚠️ Security.** The client can run shell commands (`exec_shell_command`, through `cmd /C`) and read files (`read_file`) when the model asks, **without confirmation**. `--no-tools` stops advertising the server’s tools, but the client still executes a tool call if the reply contains one. Use only a server and model you trust, and be careful with `--loopback`: speech in a video or a call becomes a prompt.

| Option | Description |
|---|---|
| `-m, --model <path>` | recognizer model, **required** |
| `--server <url>` | `http://host:port`, required |
| `-l, --lang <code>` | speech language, default `en` |
| `--api-key <key>` | sent as `Authorization: Bearer` |
| `--model-name <name>` | LLM name (default: first model served) |
| `--system <text>` | system prompt |
| `--max-history <n>` | turns kept, default 20 |
| `--no-tools` | do not send tool definitions (see warning) |
| `--no-send` | transcribe only |
| `--tts-cmd <command>` | speak replies through a long-lived TTS process (e.g. `python say.py --lang en --ack`); stdin/stdout line protocol with `--ack` |
| `--mic` / `--loopback` | audio source |
| `--list-devices` | list audio devices |
| `--list-server-models` | list the server’s models |
| `-d, --device <n>` | device index |
| `--beam <n>`, `--threads <n>` | as for `tinyasr-cli` |

```bash
CHAT=cli/target/release/tinyasr-chat.exe
M=models/en-es-it-pt.tzf.gz

# check the microphone first, nothing is sent
$CHAT -m $M -l en --server http://localhost:8081 --no-send

# voice chat
$CHAT -m $M -l en --server http://localhost:8081 --no-tools \
  --system "You are a concise assistant. Answer briefly."

# voice chat, replies spoken aloud (TTS)
$CHAT -m $M -l en --server http://localhost:8081 --no-tools \
  --system "Answer in one or two short sentences." \
  --tts-cmd "python say.py --lang en --ack"
```

## Web demo

<https://erwan2212.github.io/tinyasr/> runs recognition in the browser with WebAssembly: **audio is processed on your device**. Models are downloaded from HuggingFace on first use.

- Three sources: transcribe a file, record the microphone, or capture playing audio.
- Playing audio: in Chrome, tick “Share tab audio” or “Share system audio”. Without an audio track, the page falls back to the microphone.
- “Save audio” keeps the recorded sound.
- `?models=<url>` loads models from another location.
- A service worker enables multi-threading on GitHub Pages (the page reloads once on the first visit).

The page is published from the `gh-pages` branch. To update it, run `web/build.sh`, then copy the `.wasm` files, `index.html` and `sw.js` to that branch.

## Comparison with Whisper

### Data: LibriSpeech

Download `test-clean` (2620 utterances) from [OpenSLR 12](https://www.openslr.org/12/), also mirrored on [HuggingFace](https://huggingface.co/datasets/openslr/librispeech_asr). References are in `<speaker>/<chapter>/<speaker>-<chapter>.trans.txt`, one `ID TEXT` line per utterance.

### Same file, both engines

Whisper is run with [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (`whisper-cli`, tested setup: 1.9.4 CUDA, `ggml-medium-q5_0.bin`).

```bash
F=LibriSpeech/test-clean/1089/134686/1089-134686-0000
ffmpeg -y -i $F.flac -ar 16000 -ac 1 ref.wav

time cli/target/release/tinyasr-cli.exe \
  -m models/en-es-it-pt.tzf.gz -l en -o out_tinyasr.txt ref.wav

time whisper-1.9.4-cuda/whisper-cli.exe \
  -m whisper-1.9.4-cuda/ggml-medium-q5_0.bin -l en -otxt -of out_whisper ref.wav
```

`-otxt -of out_whisper` writes `out_whisper.txt`. `-osrt`, `-ovtt` and `-ojson` give other formats.

### Word error rate over several files

Save as `wer.py` and run `python wer.py LibriSpeech/test-clean 100` from the repository root (needs `pip install jiwer`). Adjust `CLI` on Linux.

```python
import pathlib, re, subprocess, sys, time
import jiwer

CLI = "cli/target/release/tinyasr-cli.exe"
MODEL = "models/en-es-it-pt.tzf.gz"

def norm(s):
    return " ".join(re.sub(r"[^a-z0-9' ]", " ", s.lower()).split())

root, limit = pathlib.Path(sys.argv[1]), int(sys.argv[2])
items = [line.split(" ", 1) + [t.parent]
         for t in sorted(root.rglob("*.trans.txt"))
         for line in t.read_text().splitlines()][:limit]
refs, hyps, start = [], [], time.time()
for uid, text, folder in items:
    out = subprocess.run([CLI, "-m", MODEL, "-l", "en", str(folder / f"{uid}.flac")],
                         capture_output=True, encoding="utf-8", check=True).stdout
    refs.append(norm(text))
    hyps.append(norm(out))
print(f"{len(refs)} files, WER {100 * jiwer.wer(refs, hyps):.2f} %, "
      f"{time.time() - start:.1f} s")
```

For Whisper, apply the same normalization to its output. The timing includes loading the model for every file.

### Reference figures

These WER figures (%, lower is better) come from upstream’s [benchmark.html](benchmark.html), with up to 400 clips per set. They are published by the tinyasr authors and were **not reproduced here**. Whisper medium, used above, is not in that table.

| Set | tinyasr | Whisper Small | Whisper Turbo | Whisper Large v3 |
|---|---|---|---|---|
| English, LibriSpeech *other* | 8.30 | 7.02 | 3.63 | 3.34 |
| English, FLEURS | 7.77 | 6.69 | 4.69 | 4.09 |
| English, Common Voice | 13.48 | 14.89 | 10.36 | 8.50 |
| French, FLEURS | 8.82 | 14.42 | 5.46 | 5.50 |
| French, Common Voice | 13.55 | 20.01 | 10.75 | 10.13 |

### Takeaways

- **Size:** about 34 MB for a tinyasr pack, against roughly 0.5 GB for Whisper Small, 1.6 GB for Turbo and 3.1 GB for Large v3.
- **Accuracy:** on these sets, Turbo and Large v3 make fewer errors. Against Small, tinyasr is close in English and clearly better in French.
- **Use tinyasr** for live or embedded use and modest hardware; **use Whisper** (large models) when accuracy matters most.
- **Fair comparison:** use the same audio, normalization and hardware. A GPU Whisper timed against a CPU tinyasr does not compare the models alone.
- LibriSpeech is read, clean speech in `test-clean`: do not extrapolate its results to meetings or noisy audio.

## Differences from upstream

- `cli/`: the three tools above.
- `web/`: loopback capture, models loaded from HuggingFace, revised interface.
- `src/model.rs`: `best()` ignores hypotheses that emitted no token, merged with upstream’s `lost_text` fallback. Debug logs: `TINYASR_DEBUG_BEAM=1`, `TINYASR_DEBUG_BEAM_FRAMES=1`.

See [LICENSE](LICENSE) for the licence.
