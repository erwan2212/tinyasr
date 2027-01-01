// tinyasr-cli: transcribe a WAV file with the tinyasr library.
//
// Usage:
//   tinyasr-cli [options] <audio.wav>
//
// Options:
//   -m, --model <path>      recognizer model (.tzf or .tzf.gz). Required unless --list-langs.
//       --vad <path>        Silero VAD ONNX (.onnx or .onnx.gz). Default: silero_vad.onnx(.gz) beside the model.
//       --para <path>       paragraph model (.tpar or .tpar.gz), optional.
//   -l, --lang <code>       language code (e.g. "en"). Required unless --auto.
//       --auto              detect the language with tinylid among the model's languages.
//       --lid <path>        tinylid model (.bin or .bin.gz). Default: tinylid.bin(.gz) beside the model.
//       --threads <n>       worker threads (default: all cores).
//       --beam <n>          beam width (default: 4; 1 = greedy/fastest).
//       --list-langs        print the model's languages and exit.
//       --json              output JSON with word timestamps.
//   -o, --output <path>     write transcript to a file instead of stdout.
//   -h, --help

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

fn gunzip_if_needed(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if path.extension().map(|e| e.eq_ignore_ascii_case("gz")).unwrap_or(false) {
        let mut d = flate2::read::GzDecoder::new(bytes.as_slice());
        let mut out = Vec::new();
        d.read_to_end(&mut out).map_err(|e| format!("cannot decompress {}: {e}", path.display()))?;
        Ok(out)
    } else {
        Ok(bytes)
    }
}

/// Minimal WAV reader: RIFF/WAVE, PCM 16/24/32 or IEEE float 32, any channel count (down-mixed to mono).
fn read_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let data: &[u8] = &data;
    if data.len() < 12 {
        return Err("not a WAV file (too short)".into());
    }
    if &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a WAV file (bad RIFF header)".into());
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u32, u32, u32, u32)> = None; // (channels, sample_rate, bits, audio_format)
    let mut samples: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        if body > data.len() {
            break;
        }
        // a chunk header may claim more than the file holds (truncated/lying WAVs): clamp
        let size = size.min(data.len() - body);
        match id {
            b"fmt " if size >= 16 => {
                let afmt = u16::from_le_bytes(data[body..body + 2].try_into().unwrap()) as u32;
                let ch = u16::from_le_bytes(data[body + 2..body + 4].try_into().unwrap()) as u32;
                let rate = u32::from_le_bytes(data[body + 4..body + 8].try_into().unwrap());
                let bits = u16::from_le_bytes(data[body + 14..body + 16].try_into().unwrap()) as u32;
                fmt = Some((ch, rate, bits, afmt));
            }
            // the data chunk's size field may lie (or overflow u32 on big files): use the real remainder
            b"data" => samples = Some(&data[body..]),
            _ => {}
        }
        pos = body + size + (size & 1); // chunks are word-aligned
    }
    let (ch, rate, bits, afmt) = fmt.ok_or("WAV file has no fmt chunk")?;
    let samples = samples.ok_or("WAV file has no data chunk")?;
    if ch == 0 {
        return Err("WAV has 0 channels".into());
    }
    let frame = ch as usize * (bits as usize / 8);
    if frame == 0 {
        return Err("WAV frame size is 0".into());
    }
    let frames = samples.len() / frame;
    let samples = &samples[..frames * frame]; // drop a trailing partial frame
    if matches!(afmt, 1) && !matches!(bits, 8 | 16 | 24 | 32) {
        return Err(format!("unsupported PCM bit depth: {bits}"));
    }
    if afmt != 1 && afmt != 3 {
        return Err(format!("unsupported WAV format: format={afmt} (only PCM and IEEE float)"));
    }
    let step = bits as usize / 8;
    // decode one sample, down-mixing all channels of the frame to mono in a single pass
    let decode = |off: usize| -> f32 {
        let s = match (afmt, bits) {
            (1, 16) => f32::from(i16::from_le_bytes([samples[off], samples[off + 1]])) / 32768.0,
            (1, 24) => {
                let v = (samples[off] as i32) | ((samples[off + 1] as i32) << 8) | ((samples[off + 2] as i32) << 16);
                let v = if v & 0x800000 != 0 { v | !0xFFFFFF } else { v };
                v as f32 / 8388608.0
            }
            (1, 32) => i32::from_le_bytes([samples[off], samples[off + 1], samples[off + 2], samples[off + 3]]) as f32 / 2147483648.0,
            (1, 8) => (samples[off] as f32 - 128.0) / 128.0,
            (3, 32) => f32::from_bits(u32::from_le_bytes([samples[off], samples[off + 1], samples[off + 2], samples[off + 3]])),
            _ => unreachable!(),
        };
        s.clamp(-1.0, 1.0)
    };
    let mut mono = vec![0f32; frames];
    for i in 0..frames {
        let base = i * frame;
        if ch == 1 {
            mono[i] = decode(base);
        } else {
            let mut acc = 0f32;
            for c in 0..ch as usize {
                acc += decode(base + c * step);
            }
            mono[i] = acc / ch as f32;
        }
    }
    Ok((mono, rate))
}

/// Linear-interpolation resample to 16 kHz (adequate for speech; ASR models are narrow-band anyway).
fn resample(audio: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return audio.to_vec();
    }
    let n = (audio.len() as f64 * to as f64 / from as f64).ceil() as usize;
    let mut out = Vec::with_capacity(n);
    let step = from as f64 / to as f64;
    for i in 0..n {
        let x = i as f64 * step;
        let i0 = x.floor() as usize;
        let i1 = (i0 + 1).min(audio.len() - 1);
        let i0 = i0.min(audio.len() - 1);
        let f = (x - i0 as f64) as f32;
        out.push(audio[i0] * (1.0 - f) + audio[i1] * f);
    }
    out
}

struct Args {
    model: Option<PathBuf>,
    vad: Option<PathBuf>,
    para: Option<PathBuf>,
    lang: Option<String>,
    auto: bool,
    lid: Option<PathBuf>,
    threads: Option<usize>,
    beam: Option<usize>,
    context: Vec<String>,
    list_langs: bool,
    json: bool,
    srt: bool,
    output: Option<PathBuf>,
    input: Option<PathBuf>,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut a = Args {
        model: None, vad: None, para: None, lang: None, auto: false, lid: None,
        threads: None, beam: None, context: Vec::new(), list_langs: false, json: false, srt: false, output: None, input: None,
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let s = argv[i].as_str();
        let mut next = |name: &str| -> Result<String, String> {
            i += 1;
            argv.get(i).cloned().ok_or_else(|| format!("{name} needs a value"))
        };
        match s {
            "-m" | "--model" => a.model = Some(PathBuf::from(next("--model")?)),
            "--vad" => a.vad = Some(PathBuf::from(next("--vad")?)),
            "--para" => a.para = Some(PathBuf::from(next("--para")?)),
            "-l" | "--lang" => a.lang = Some(next("--lang")?),
            "--auto" => a.auto = true,
            "--lid" => a.lid = Some(PathBuf::from(next("--lid")?)),
            "--threads" => a.threads = Some(next("--threads")?.parse().map_err(|e| format!("bad --threads: {e}"))?),
            "--beam" => a.beam = Some(next("--beam")?.parse().map_err(|e| format!("bad --beam: {e}"))?),
            "--context" => {
                let v = next("--context")?;
                a.context.extend(v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
            }
            "--list-langs" => a.list_langs = true,
            "--json" => a.json = true,
            "--srt" => a.srt = true,
            "-o" | "--output" => a.output = Some(PathBuf::from(next("--output")?)),
            "-h" | "--help" => {
                print!(
                    "tinyasr-cli: transcribe WAV files on-device.\n\n\
                     Usage: tinyasr-cli [options] <audio.wav>\n\n\
                     Options:\n\
                     \x20 -m, --model <path>    recognizer model (.tzf/.tzf.gz)      required\n\
                     \x20     --vad <path>      Silero VAD ONNX (.onnx/.onnx.gz)   default: beside model\n\
                     \x20     --para <path>     paragraph model (.tpar/.tpar.gz)   optional\n\
                     \x20 -l, --lang <code>     language code (e.g. en)           required unless --auto\n\
                     \x20     --auto            detect language with tinylid\n\
                     \x20     --lid <path>      tinylid model (.bin/.bin.gz)      default: beside model\n\
                     \x20     --threads <n>     worker threads (default: all cores)\n\
                     \x20     --beam <n>        beam width (default 4, 1=fastest)\n\
                     \x20     --list-langs      print model's languages and exit\n\
                     \x20     --json            JSON output with word timestamps\n\
                     \x20     --srt             SubRip subtitles (.srt) output\n\"
                     \x20 -o, --output <path>   write transcript to file\n"
                );
                return Ok(());
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ => {
                if a.input.is_some() {
                    return Err("only one input file allowed".into());
                }
                a.input = Some(PathBuf::from(s));
            }
        }
        i += 1;
    }

    let model_path = a.model.clone().ok_or("--model is required (see --help)")?;
    let asr_bytes = gunzip_if_needed(&model_path)?;
    let dir = model_path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let vad_path = a.vad.clone().unwrap_or_else(|| {
        let plain = dir.join("silero_vad.onnx");
        if plain.exists() { plain } else { dir.join("silero_vad.onnx.gz") }
    });
    let vad_bytes = gunzip_if_needed(&vad_path)?;
    let mut models = tinyasr::Models::load(tinyasr::Files { asr: &asr_bytes, vad: &vad_bytes })
        .map_err(|e| format!("model load failed: {e}"))?;
    if let Some(t) = a.threads {
        models.set_threads(t);
    }
    let para_path = a.para.clone().or_else(|| {
        let plain = dir.join("tinypar.tpar");
        if plain.exists() { Some(plain) } else { None }
    });
    if let Some(p) = &para_path {
        let para = gunzip_if_needed(p)?;
        models.set_para(Some(&para)).map_err(|e| format!("paragraph model: {e}"))?;
    }

    if a.list_langs {
        for l in models.langs() {
            println!("{l}");
        }
        return Ok(());
    }

    let input = a.input.clone().ok_or("input audio file required (see --help)")?;
    let (audio, rate) = read_wav(&input)?;
    let audio = if rate == tinyasr::SAMPLE_RATE { audio } else { resample(&audio, rate, tinyasr::SAMPLE_RATE) };
    eprintln!("audio: {:.1}s @ {} Hz -> 16 kHz", audio.len() as f32 / 16000.0, rate);

    let lang: String = if let Some(l) = &a.lang {
        l.clone()
    } else if a.auto {
        let lid_path = a.lid.clone().unwrap_or_else(|| {
            let plain = dir.join("tinylid.bin");
            if plain.exists() { plain } else { dir.join("tinylid.bin.gz") }
        });
        let lid_bytes = gunzip_if_needed(&lid_path)?;
        let mut lid = tinyasr::lid::Model::from_bytes(&lid_bytes).map_err(|e| format!("tinylid: {e}"))?;
        lid.set_vad(&vad_bytes).map_err(|e| format!("tinylid VAD: {e}"))?;
        if let Some(t) = a.threads { lid.set_threads(t); }
        let candidates: Vec<&str> = models.langs();
        lid.detect(&audio, &candidates)
            .map(|(l, p)| { eprintln!("detected language: {l} (p={p:.2})"); l })
            .ok_or("tinylid heard no speech; pass --lang explicitly")?
    } else {
        return Err("--lang <code> is required (or --auto with a tinylid model beside it)".into());
    };

    let mut t = tinyasr::Transcription::new(&models, &lang, a.beam.unwrap_or(tinyasr::DEFAULT_BEAM))
        .map_err(|e| format!("transcription: {e}"))?;
    if !a.context.is_empty() {
        t.set_context_phrases(&a.context.iter().map(|s| s.as_str()).collect::<Vec<_>>(), 0.0);
        eprintln!("context biasing: {} phrases", a.context.len());
    }
    // feed in 1-second chunks
    for chunk in audio.chunks(tinyasr::SAMPLE_RATE as usize) {
        t.push(chunk);
    }
    t.finish();

    let mut words: Vec<serde_like_word> = Vec::new();
    for piece in t {
        for w in piece {
            words.push(serde_like_word { text: w.text, start: w.start, end: w.end, join: w.join });
        }
    }

    let mut out_text = String::new();
    if a.srt {
        out_text = build_srt(&words);
    } else if a.json {
        out_text.push_str("[\n");
        for (i, w) in words.iter().enumerate() {
            out_text.push_str(&format!(
                "  {{\"text\": \"{}\", \"start\": {:.3}, \"end\": {:.3}{}",
                escape_json(&w.text), w.start, w.end,
                if w.join { ", \"join\": true" } else { "" }
            ));
            out_text.push_str(if i + 1 < words.len() { "},\n" } else { "}\n" });
        }
        out_text.push_str("]\n");
    } else {
        let mut first = true;
        for w in &words {
            if w.join || first {
                out_text.push_str(&w.text);
            } else {
                out_text.push(' ');
                out_text.push_str(&w.text);
            }
            first = false;
        }
        out_text.push('\n');
    }

    match &a.output {
        Some(p) => {
            std::fs::write(p, out_text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
            eprintln!("wrote {} ({} words)", p.display(), words.len());
        }
        None => {
            print!("{out_text}");
            let _ = std::io::stdout().flush();
        }
    }
    Ok(())
}

struct serde_like_word {
    text: String,
    start: f32,
    end: f32,
    join: bool,
}

fn srt_time(t: f32) -> String {
    let t = t.max(0.0);
    let h = (t / 3600.0) as u32;
    let m = ((t / 60.0) as u32) % 60;
    let s = (t as u32) % 60;
    let ms = ((t - t.floor()) * 1000.0).round() as u32;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// Group words into subtitle cues: break on a pause > 0.6 s, a cue longer than 7 s,
/// or when the cue text would exceed 60 characters; split long cues into at most 2 lines.
fn build_srt(words: &[serde_like_word]) -> String {
    const MAX_GAP: f32 = 0.6;
    const MAX_DUR: f32 = 7.0;
    const MAX_CHARS: usize = 60;
    let mut cues: Vec<(f32, f32, Vec<String>)> = Vec::new();
    let mut cur: Option<(f32, f32, Vec<String>)> = None;
    for w in words {
        let word = w.text.trim().to_string();
        if word.is_empty() { continue; }
        let break_here = match &cur {
            None => false,
            Some((_, prev_end, texts)) => {
                let chars: usize = texts.iter().map(|t| t.chars().count()).sum::<usize>() + word.chars().count() + 1;
                w.start - prev_end > MAX_GAP || w.end - cur.as_ref().unwrap().0 > MAX_DUR || chars > MAX_CHARS
            }
        };
        if break_here {
            let c = cur.take().unwrap();
            cues.push(c);
            cur = Some((w.start, w.end, vec![word]));
        } else {
            match &mut cur {
                None => cur = Some((w.start, w.end, vec![word])),
                Some((_, end, texts)) => {
                    *end = w.end;
                    texts.push(word);
                }
            }
        }
    }
    if let Some(c) = cur {
        cues.push(c);
    }
    let mut out = String::new();
    for (i, (start, end, texts)) in cues.iter().enumerate() {
        let text = texts.join(" ");
        let chars = text.chars().count();
        let body = if chars > MAX_CHARS && text.contains(' ') {
            let mut best = 0usize;
            let mut best_diff = usize::MAX;
            for (k, ch) in text.char_indices() {
                if ch == ' ' && k > 0 {
                    let d = k * 2;
                    let diff = if d > chars { d - chars } else { chars - d };
                    if diff < best_diff { best_diff = diff; best = k; }
                }
            }
            if best > 0 { format!("{}\n{}", &text[..best].trim_end(), &text[best..].trim_start()) } else { text }
        } else {
            text
        };
        out.push_str(&format!("{}\n{} --> {}\n{}\n\n", i + 1, srt_time(*start), srt_time(*end), body));
    }
    out
}

fn escape_json(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}
