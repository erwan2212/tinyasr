// tinyasr-cli: transcribe an audio file with the tinyasr library.
//
// WAV files use the built-in reader; other formats (MP3, FLAC, OGG, M4A/MP4,
// AIFF, ...) are decoded via BASS — the same approach as the whisper-fpc
// project: BASS_StreamCreateFile decodes the file, a BASSmix mixer forced to
// 16 kHz mono float down-mixes and resamples, BASS_ChannelGetData drains it.
// Requires bass.dll + bassmix.dll next to the executable (and bass_aac.dll
// for AAC/M4A/MP4, bassflac.dll for FLAC).
//
// Usage:
//   tinyasr-cli [options] <audio>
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

use std::ffi::{c_void, CString};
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

// ---- BASS decoding for non-WAV formats (whisper-fpc approach) ----
//
// DLLs are loaded at runtime (LoadLibraryA/GetProcAddress) so the CLI builds
// and runs for WAV without any DLL present; BASS decoding needs them next to
// the executable: bass.dll, bassmix.dll, and bass_aac.dll for AAC/M4A/MP4.

#[cfg(windows)]
mod os {
    use std::ffi::{c_char, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    pub const BASS: &str = "bass.dll";
    pub const MIX: &str = "bassmix.dll";
    pub const AAC: &str = "bass_aac.dll";
    pub const FLAC: &str = "bassflac.dll";
    pub const DEVICE: i32 = -1;
    pub const PATH_FLAG: u32 = 0x8000_0000; // BASS_UNICODE

    /// NUL-terminated UTF-16 path.
    pub fn path(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }
    pub fn open(p: &Path) -> *mut c_void {
        unsafe { LoadLibraryW(path(p).as_ptr()) }
    }
    pub unsafe fn symbol(h: *mut c_void, name: *const c_char) -> *mut c_void {
        GetProcAddress(h, name)
    }
}

#[cfg(unix)]
mod os {
    use std::ffi::{c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "dl")]
    extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    pub const BASS: &str = "libbass.so";
    pub const MIX: &str = "libbassmix.so";
    pub const AAC: &str = "libbass_aac.so";
    pub const FLAC: &str = "libbassflac.so";
    pub const DEVICE: i32 = 0; // "no sound": decoding needs no sound card
    pub const PATH_FLAG: u32 = 0; // paths are plain bytes

    /// NUL-terminated byte path.
    pub fn path(p: &Path) -> Vec<u8> {
        p.as_os_str().as_bytes().iter().copied().chain(std::iter::once(0)).collect()
    }
    pub fn open(p: &Path) -> *mut c_void {
        // RTLD_NOW | RTLD_GLOBAL (Linux values): add-ons need libbass symbols.
        unsafe { dlopen(path(p).as_ptr().cast(), 0x2 | 0x100) }
    }
    pub unsafe fn symbol(h: *mut c_void, name: *const c_char) -> *mut c_void {
        dlsym(h, name)
    }
}

/// Directory of the executable, where the BASS libraries are looked up first.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

const BASS_STREAM_DECODE: u32 = 0x0020_0000;
const BASS_SAMPLE_FLOAT: u32 = 0x0000_0100;
const BASS_MIXER_CHAN_DOWNMIX: u32 = 0x0040_0000;
const BASS_MIXER_CHAN_NORAMPIN: u32 = 0x0080_0000;

type BassInit = unsafe extern "system" fn(i32, u32, u32, *mut c_void, *const c_void) -> i32;
type StreamCreateFile = unsafe extern "system" fn(u32, *const c_void, u64, u64, u32) -> u32;
type ChannelGetData = unsafe extern "system" fn(u32, *mut c_void, u32) -> u32;
type StreamFree = unsafe extern "system" fn(u32) -> i32;
type ErrorGetCode = unsafe extern "system" fn() -> i32;
type PluginLoad = unsafe extern "system" fn(*const c_void, u32) -> u32;
type MixerCreate = unsafe extern "system" fn(u32, u32, u32) -> u32;
type MixerAddChannel = unsafe extern "system" fn(u32, u32, u32) -> i32;

struct Bass {
    init: BassInit,
    stream_create_file: StreamCreateFile,
    channel_get_data: ChannelGetData,
    stream_free: StreamFree,
    error_get_code: ErrorGetCode,
    plugin_load: PluginLoad,
    mixer_create: MixerCreate,
    mixer_add_channel: MixerAddChannel,
    aac_plugin_loaded: bool,
    flac_plugin_loaded: bool,
    initialized: bool,
}

impl Bass {
    fn load() -> Result<Bass, String> {
        fn sym<T>(h: *mut c_void, n: &str) -> Result<T, String> {
            let n = CString::new(n).unwrap();
            let p = unsafe { os::symbol(h, n.as_ptr()) };
            if p.is_null() {
                return Err(format!("BASS library is missing the symbol {n:?}"));
            }
            // SAFETY: the symbol was resolved from the DLL and matches the declared signature;
            // function pointers and raw pointers are the same size.
            Ok(unsafe { std::mem::transmute_copy(&p) })
        }
        fn load_lib(name: &str) -> Result<*mut c_void, String> {
            // Next to the executable first, then the system search path.
            let local = exe_dir().map(|d| d.join(name)).filter(|p| p.exists());
            let h = os::open(local.as_deref().unwrap_or(Path::new(name)));
            if h.is_null() {
                return Err(format!("cannot load {name} (copy it next to tinyasr-cli; see un4seen.com)"));
            }
            Ok(h)
        }
        let bass = load_lib(os::BASS)?;
        let mix = load_lib(os::MIX)?;
        let mut b = Bass {
            init: sym(bass, "BASS_Init")?,
            stream_create_file: sym(bass, "BASS_StreamCreateFile")?,
            channel_get_data: sym(bass, "BASS_ChannelGetData")?,
            stream_free: sym(bass, "BASS_StreamFree")?,
            error_get_code: sym(bass, "BASS_ErrorGetCode")?,
            plugin_load: sym(bass, "BASS_PluginLoad")?,
            mixer_create: sym(mix, "BASS_Mixer_StreamCreate")?,
            mixer_add_channel: sym(mix, "BASS_Mixer_StreamAddChannel")?,
            aac_plugin_loaded: false,
            flac_plugin_loaded: false,
            initialized: false,
        };
        // Initialize BASS (required before creating streams).
        // SAFETY: BASS_Init with NULL window is valid.
        let r = unsafe { (b.init)(os::DEVICE, 44100, 0, std::ptr::null_mut(), std::ptr::null()) };
        if r == 0 {
            let code = unsafe { (b.error_get_code)() };
            if code != 14 {
                // 14 = already initialized; anything else is fatal.
                return Err(format!("BASS_Init failed (error {code})"));
            }
        }
        b.initialized = true;
        // Optional plugins (other formats are decoded by BASS core). Look for
        // them next to the executable: BASS_AAC for AAC/M4A/MP4, BASS_FLAC
        // for FLAC.
        for (plugin, loaded) in [
            (os::AAC, &mut b.aac_plugin_loaded),
            (os::FLAC, &mut b.flac_plugin_loaded),
        ] {
            if let Some(plugin) = exe_dir().map(|d| d.join(plugin)).filter(|p| p.exists()) {
                let name = os::path(&plugin);
                // SAFETY: name is NUL-terminated in the platform's encoding.
                *loaded = unsafe { (b.plugin_load)(name.as_ptr().cast(), os::PATH_FLAG) } != 0;
            }
        }
        Ok(b)
    }

    fn error(&self, code: i32) -> String {
        match code {
            2 => "cannot open the file".into(),
            17 => "file does not contain audio".into(),
            31 => "file has no sample data".into(),
            41 => "unsupported file format".into(),
            44 => "codec is not available".into(),
            _ => format!("BASS error {code}"),
        }
    }
}

/// Decode any non-WAV audio file (MP3, FLAC, OGG, M4A/MP4, AIFF, ...) to mono
/// float samples at 16 kHz via BASS + BASSmix, as in whisper-fpc.
fn read_audio_bass(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let bass = Bass::load()?;
    let needs_aac = matches!(ext.as_str(), "mp4" | "m4a" | "aac" | "mov");
    if needs_aac && !bass.aac_plugin_loaded {
        return Err(format!(
            "cannot decode .{ext}: {} could not be loaded from the folder of tinyasr-cli",
            os::AAC
        ));
    }
    if ext == "flac" && !bass.flac_plugin_loaded {
        return Err(format!(
            "cannot decode .{ext}: {} could not be loaded from the folder of tinyasr-cli",
            os::FLAC
        ));
    }
    let name = os::path(path);
    // BASS auto-detects the format from the file content (BASS_UNICODE: wide path).
    // SAFETY: name is NUL-terminated UTF-16.
    let decoder = unsafe { (bass.stream_create_file)(0, name.as_ptr().cast(), 0, 0, BASS_STREAM_DECODE | os::PATH_FLAG) };
    if decoder == 0 {
        let code = unsafe { (bass.error_get_code)() };
        return Err(format!("{}: {} (BASS code {code})", path.display(), bass.error(code)));
    }
    // Mixer forced to 16 kHz mono float: it resamples and down-mixes for us.
    // SAFETY: decoder is a valid stream handle.
    let mixer = unsafe { (bass.mixer_create)(16000, 1, BASS_STREAM_DECODE | BASS_SAMPLE_FLOAT) };
    if mixer == 0 {
        let code = unsafe { (bass.error_get_code)() };
        unsafe { (bass.stream_free)(decoder) };
        return Err(format!("BASS_Mixer_StreamCreate failed (BASS code {code})"));
    }
    // SAFETY: mixer and decoder are valid handles.
    if unsafe { (bass.mixer_add_channel)(mixer, decoder, BASS_MIXER_CHAN_DOWNMIX | BASS_MIXER_CHAN_NORAMPIN) } == 0 {
        let code = unsafe { (bass.error_get_code)() };
        unsafe { (bass.stream_free)(mixer); (bass.stream_free)(decoder) };
        return Err(format!("BASS_Mixer_StreamAddChannel failed (BASS code {code})"));
    }
    // Drain the mixer in 1-second chunks (float32 samples).
    let mut out: Vec<f32> = Vec::new();
    let mut buf = vec![0f32; 16000];
    loop {
        // SAFETY: buf is a valid float buffer of `buf.len() * 4` bytes.
        let n = unsafe { (bass.channel_get_data)(mixer, buf.as_mut_ptr() as *mut c_void, (buf.len() * 4) as u32) };
        if n == u32::MAX {
            // -1 = error
            let code = unsafe { (bass.error_get_code)() };
            unsafe { (bass.stream_free)(mixer); (bass.stream_free)(decoder) };
            return Err(format!("{}: decode failed: {} (BASS code {code})", path.display(), bass.error(code)));
        }
        if n == 0 {
            break; // end of stream
        }
        out.extend_from_slice(&buf[..(n / 4) as usize]);
    }
    unsafe { (bass.stream_free)(mixer); (bass.stream_free)(decoder) };
    if out.is_empty() {
        return Err(format!("{}: no audio data", path.display()));
    }
    Ok((out, 16000))
}

/// Read audio from any supported file: WAV via the built-in reader, everything
/// else via BASS.
fn read_audio(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext == "wav" {
        read_wav(path)
    } else {
        read_audio_bass(path)
    }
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
                    "tinyasr-cli: transcribe audio files on-device.\n\n\
                     Usage: tinyasr-cli [options] <audio>\n\n\
                     WAV uses the built-in reader; MP3/FLAC/OGG/M4A/MP4/AIFF... are\n\
                     decoded via BASS (bass, bassmix; bass_aac + bassflac plugins\n\
                     for AAC/MP4/FLAC: .dll or lib*.so, next to the executable).\n\n\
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
    let (audio, rate) = read_audio(&input)?;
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
