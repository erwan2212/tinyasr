#!/usr/bin/env python3
"""Speak text read from stdin, one line at a time (Supertonic 3 via sherpa-onnx).

pip install sherpa-onnx sounddevice soundfile
"""
import argparse
import pathlib
import re
import sys

import sherpa_onnx
import soundfile as sf

p = argparse.ArgumentParser()
p.add_argument("--model", default="sherpa-onnx-supertonic-3-tts-int8-2026-05-11")
p.add_argument("--lang", default="en")
p.add_argument("--voice", type=int, default=0, help="0 to 9")
p.add_argument("--speed", type=float, default=1.0)
p.add_argument("--steps", type=int, default=8, help="more = better, slower")
p.add_argument("--ack", action="store_true",
               help="print 'done' after each line (used by tinyasr-chat)")
p.add_argument("--wav", help="write WAV file(s) instead of playing")
a = p.parse_args()

d = pathlib.Path(a.model)
config = sherpa_onnx.OfflineTtsConfig(
    model=sherpa_onnx.OfflineTtsModelConfig(
        supertonic=sherpa_onnx.OfflineTtsSupertonicModelConfig(
            duration_predictor=str(d / "duration_predictor.int8.onnx"),
            text_encoder=str(d / "text_encoder.int8.onnx"),
            vector_estimator=str(d / "vector_estimator.int8.onnx"),
            vocoder=str(d / "vocoder.int8.onnx"),
            tts_json=str(d / "tts.json"),
            unicode_indexer=str(d / "unicode_indexer.bin"),
            voice_style=str(d / "voice.bin"),
        ),
        num_threads=4,
    )
)
if not config.validate():
    sys.exit(f"model files not found in {d}")
tts = sherpa_onnx.OfflineTts(config)  # loaded once, reused for every line

if not a.wav:
    import sounddevice as sd



def decode(raw):
    """UTF-8, else the Windows console code page (cmd.exe pipes use it)."""
    try:
        return raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        fallback = "oem" if sys.platform == "win32" else "cp850"
        return raw.decode(fallback, errors="replace")


n = 0
def speak(text):
    global n
    gen = sherpa_onnx.GenerationConfig()
    gen.sid, gen.speed, gen.num_steps = a.voice, a.speed, a.steps
    gen.extra = {"lang": a.lang}
    audio = tts.generate(text, gen)
    if a.wav:
        n += 1
        out = pathlib.Path(a.wav)
        name = out if n == 1 else out.with_stem(f"{out.stem}-{n}")
        sf.write(name, audio.samples, audio.sample_rate)
    else:
        sd.play(audio.samples, audio.sample_rate)
        sd.wait()


try:
    for raw in sys.stdin.buffer:
        # drop Markdown marks and emoji so they are not read aloud
        text = re.sub(r"[*_`#|>~\U0001F000-\U0001FAFF\u2600-\u27BF]+", " ", decode(raw)).strip()
        try:
            if text:
                speak(text)
        except Exception as e:
            print(f"say.py: {e}", file=sys.stderr)
        if a.ack:
            print("done", flush=True)
except KeyboardInterrupt:
    pass