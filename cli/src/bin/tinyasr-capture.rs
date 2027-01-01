// tinyasr-capture: record audio from the microphone or the system mix (loopback,
// e.g. a YouTube video playing in Chrome) into a WAV file that tinyasr-cli can
// transcribe directly.
//
// Uses BASS + BASSWASAPI (WASAPI) — the same approach as the whisper-fpc project:
// WASAPI devices are enumerated, loopback devices capture what is playing,
// input devices capture the microphone. Samples arrive as float, are downmixed
// to mono, resampled to 16 kHz and written as 16-bit PCM WAV.
//
// Usage:
//   tinyasr-capture [options]
//
// Options:
//   --mic             capture from the microphone (default).
//   --loopback        capture the system mix (what is playing) instead.
//   --list            list WASAPI audio devices and exit.
//   -d, --device N    use device index N (from --list).
//   -s, --seconds N   record for N seconds (0 = until Ctrl+C, default 10).
//   -o, --output F    output WAV file (default: capture.wav).
//   -r, --rate N      output sample rate in Hz (default: 16000).
//   -h, --help        show this help.
//
// Requires bass.dll and basswasapi.dll next to the executable.

use std::ffi::{c_void, CStr, CString};
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---- kernel32 (already linked by the Rust standard library) ----

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(lpLibFileName: *const u8) -> *mut c_void;
    fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    fn SetConsoleCtrlHandler(
        handler: Option<extern "system" fn(ctrl_type: u32) -> i32>,
        add: i32,
    ) -> i32;
}

// ---- BASS core (bass.dll) ----

type BassInit = unsafe extern "system" fn(device: i32, freq: u32, flags: u32, win: *mut c_void, clsid: *const c_void) -> i32;
type BassFree = unsafe extern "system" fn() -> i32;
type BassErrorGetCode = unsafe extern "system" fn() -> i32;

// ---- BASS WASAPI (basswasapi.dll) ----

// WASAPIPROC: for input devices, return 1 to continue, 0 to stop.
type WasapiProc = Option<unsafe extern "system" fn(buffer: *const c_void, length: u32, user: *mut c_void) -> u32>;

#[repr(C)]
struct WasapiDeviceInfo {
    name: *const i8,
    id: *const i8,
    type_: u32,
    flags: u32,
    minperiod: f32,
    defperiod: f32,
    mixfreq: u32,
    mixchans: u32,
}

#[repr(C)]
struct WasapiInfo {
    initflags: u32,
    freq: u32,
    chans: u32,
    format: u32,
    buflen: u32,
    volmax: f32,
    volmin: f32,
    volstep: f32,
}

const BASS_DEVICE_ENABLED: u32 = 1;
const BASS_DEVICE_DEFAULT: u32 = 2;
const BASS_DEVICE_LOOPBACK: u32 = 8;
const BASS_DEVICE_INPUT: u32 = 16;

const BASS_WASAPI_AUTOFORMAT: u32 = 2;
const BASS_WASAPI_BUFFER: u32 = 4;

const WASAPI_FORMAT_FLOAT: u32 = 0;
const WASAPI_FORMAT_16BIT: u32 = 2;

struct Bass {
    init: BassInit,
    free: BassFree,
    error_get_code: BassErrorGetCode,
    wasapi_init: unsafe extern "system" fn(
        device: i32,
        freq: u32,
        chans: u32,
        flags: u32,
        buffer: f32,
        period: f32,
        proc: WasapiProc,
        user: *mut c_void,
    ) -> i32,
    wasapi_get_info: unsafe extern "system" fn(info: *mut WasapiInfo) -> i32,
    wasapi_get_device_info: unsafe extern "system" fn(device: u32, info: *mut WasapiDeviceInfo) -> i32,
    wasapi_start: unsafe extern "system" fn() -> i32,
    wasapi_stop: unsafe extern "system" fn(reset: i32) -> i32,
    wasapi_free: unsafe extern "system" fn() -> i32,
}

impl Bass {
    fn load() -> Result<Bass, String> {
        let bass = Self::load_lib("bass.dll")?;
        let wasapi = Self::load_lib("basswasapi.dll")?;
        fn sym<T>(h: *mut c_void, n: &str) -> Result<T, String> {
            let n = CString::new(n).unwrap();
            let p = unsafe { GetProcAddress(h, n.as_ptr() as *const u8) };
            if p.is_null() {
                return Err(format!("library is missing the symbol {n:?}"));
 }
            // SAFETY: the symbol was resolved from the DLL and matches the declared signature;
            // function pointers and raw pointers are the same size.
            Ok(unsafe { std::mem::transmute_copy(&p) })
        }
        Ok(Bass {
            init: sym(bass, "BASS_Init")?,
            free: sym(bass, "BASS_Free")?,
            error_get_code: sym(bass, "BASS_ErrorGetCode")?,
            wasapi_init: sym(wasapi, "BASS_WASAPI_Init")?,
            wasapi_get_info: sym(wasapi, "BASS_WASAPI_GetInfo")?,
            wasapi_get_device_info: sym(wasapi, "BASS_WASAPI_GetDeviceInfo")?,
            wasapi_start: sym(wasapi, "BASS_WASAPI_Start")?,
            wasapi_stop: sym(wasapi, "BASS_WASAPI_Stop")?,
            wasapi_free: sym(wasapi, "BASS_WASAPI_Free")?,
        })
    }

    fn load_lib(name: &str) -> Result<*mut c_void, String> {
        // SAFETY: LoadLibraryA is a plain kernel32 call with a NUL-terminated name.
        let name = CString::new(name).unwrap();
        let h = unsafe { LoadLibraryA(name.as_ptr() as *const u8) };
        if h.is_null() {
            return Err(format!("cannot load {name:?} (place it next to tinyasr-capture.exe)"));
        }
        Ok(h)
    }
}

// ---- capture state (the WASAPI callback runs on its own thread) ----

static SAMPLES: OnceLock<Mutex<Vec<f32>>> = OnceLock::new();
static STOPPED: AtomicBool = AtomicBool::new(false);
static FORMAT_FLOAT: AtomicBool = AtomicBool::new(true);

extern "system" fn on_ctrl_c(_ctrl_type: u32) -> i32 {
    STOPPED.store(true, Ordering::Relaxed);
    1 // handled
}

unsafe extern "system" fn wasapi_proc(
    buffer: *const c_void,
    length: u32,
    _user: *mut c_void,
) -> u32 {
    if STOPPED.load(Ordering::Relaxed) {
        return 0; // stop
    }
    // SAFETY: BASS guarantees `buffer` is valid for `length` bytes of samples.
    let buf = SAMPLES.get_or_init(|| Mutex::new(Vec::new()));
    if FORMAT_FLOAT.load(Ordering::Relaxed) {
        let n = (length / 4) as usize;
        let samples = unsafe { std::slice::from_raw_parts(buffer as *const f32, n) };
        if let Ok(mut b) = buf.lock() {
            b.extend_from_slice(samples);
        }
    } else {
        let n = (length / 2) as usize;
        let samples = unsafe { std::slice::from_raw_parts(buffer as *const i16, n) };
        if let Ok(mut b) = buf.lock() {
            b.extend(samples.iter().map(|&s| s as f32 / 32768.0));
        }
    }
    1 // continue
}

fn downmix_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

fn resample(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from_rate as f64 / to_rate as f64;
    let out_len = (input.len() as f64 / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let i0 = pos as usize;
        let frac = (pos - i0 as f64) as f32;
        let a = input[i0.min(input.len() - 1)];
        let b = input[(i0 + 1).min(input.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

fn float_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
        .collect()
}

fn write_wav(path: &std::path::Path, samples: &[i16], rate: u32) -> std::io::Result<()> {
    let mut f = File::create(path)?;
    let data_bytes = (samples.len() * 2) as u32;
    let mut hdr = Vec::with_capacity(44);
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    hdr.extend_from_slice(b"WAVEfmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    hdr.extend_from_slice(&1u16.to_le_bytes()); // PCM
    hdr.extend_from_slice(&1u16.to_le_bytes()); // mono
    hdr.extend_from_slice(&rate.to_le_bytes());
    hdr.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    hdr.extend_from_slice(&2u16.to_le_bytes()); // block align
    hdr.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&data_bytes.to_le_bytes());
    f.write_all(&hdr)?;
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&bytes)?;
    Ok(())
}

fn device_name(info: &WasapiDeviceInfo) -> String {
    // SAFETY: name is a NUL-terminated C string owned by BASS.
    unsafe { CStr::from_ptr(info.name) }.to_string_lossy().into_owned()
}

fn device_type_name(t: u32) -> &'static str {
    match t {
        0 => "network",
        1 => "speakers",
        2 => "line-level",
        3 => "headphones",
        4 => "microphone",
        5 => "headset",
        6 => "handset",
        7 => "digital",
        8 => "SPDIF",
        9 => "HDMI",
        _ => "unknown",
    }
}

fn print_help() {
    println!(
        "tinyasr-capture: record microphone or system audio to a WAV file.\n\n\
         Usage: tinyasr-capture [options]\n\n\
         Options:\n\
         \x20 --mic              capture from the microphone (default)\n\
         \x20 --loopback         capture the system mix (what is playing, e.g. Chrome)\n\
         \x20 --list             list WASAPI audio devices and exit\n\
         \x20 -d, --device N     use device index N (from --list)\n\
         \x20 -s, --seconds N    record for N seconds (0 = until Ctrl+C, default 10)\n\
         \x20 -o, --output F     output WAV (default capture.wav)\n\
         \x20 -r, --rate N       output sample rate (default 16000)\n\
         \x20 -h, --help         show this help\n"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut mode: Option<bool> = None; // Some(true)=loopback, Some(false)=mic
    let mut list = false;
    let mut device: Option<i32> = None;
    let mut seconds: u64 = 10;
    let mut rate: u32 = 16000;
    let mut out = std::path::PathBuf::from("capture.wav");

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mic" => mode = Some(false),
            "--loopback" => mode = Some(true),
            "--list" => list = true,
            "-d" | "--device" => {
                device = args
                    .get(i + 1)
                    .and_then(|s| s.parse().ok())
                    .or_else(|| {
                        eprintln!("--device needs a number");
                        std::process::exit(1)
                    });
                i += 1;
            }
            "-s" | "--seconds" => {
                seconds = args
                    .get(i + 1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| {
                        eprintln!("--seconds needs a number");
                        std::process::exit(1)
                    });
                i += 1;
            }
            "-o" | "--output" => {
                out = std::path::PathBuf::from(
                    args.get(i + 1).cloned().unwrap_or_else(|| {
                        eprintln!("--output needs a path");
                        std::process::exit(1)
                    }),
                );
                i += 1;
            }
            "-r" | "--rate" => {
                rate = args
                    .get(i + 1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| {
                        eprintln!("--rate needs a number");
                        std::process::exit(1)
                    });
                i += 1;
            }
            "-h" | "--help" => {
                print_help();
                return;
            }
            other => {
                eprintln!("unknown option: {other}");
                std::process::exit(1);
            }
        }
        i += 1;
    }

    let bass = match Bass::load() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    // Enumerate WASAPI devices.
    // SAFETY: GetDeviceInfo writes into a valid struct; loop until it returns 0.
    let mut devices = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut info = WasapiDeviceInfo {
            name: std::ptr::null(),
            id: std::ptr::null(),
            type_: 0,
            flags: 0,
            minperiod: 0.0,
            defperiod: 0.0,
            mixfreq: 0,
            mixchans: 0,
        };
        if unsafe { (bass.wasapi_get_device_info)(idx, &mut info) } == 0 {
            break;
        }
        devices.push(info);
        idx += 1;
    }

    if list {
        println!("WASAPI audio devices:");
        for (i, d) in devices.iter().enumerate() {
            let kind = if d.flags & BASS_DEVICE_LOOPBACK != 0 {
                "loopback"
            } else if d.flags & BASS_DEVICE_INPUT != 0 {
                "input"
            } else {
                "output"
            };
            let enabled = d.flags & BASS_DEVICE_ENABLED != 0;
            let default = d.flags & BASS_DEVICE_DEFAULT != 0;
            println!(
                "  [{i}] {:<45} {:<11} {:<8} {}x{} Hz {}",
                device_name(d),
                device_type_name(d.type_),
                kind,
                d.mixchans,
                d.mixfreq,
                if enabled { "enabled" } else { "disabled" }
            );
            if default {
                println!("       ^ default");
            }
        }
        return;
    }

    let want_loopback = mode.unwrap_or(false);

    // Pick a device: explicit index, else default of the wanted kind, else first of the kind.
    let picked = match device {
        Some(d) if (d as usize) < devices.len() => Some(d),
        Some(d) => {
            eprintln!("device index {d} out of range (use --list)");
            std::process::exit(1);
        }
        None => {
            let matches = |d: &WasapiDeviceInfo| {
                d.flags & BASS_DEVICE_ENABLED != 0
                    && if want_loopback {
                        d.flags & BASS_DEVICE_LOOPBACK != 0
                    } else {
                        d.flags & BASS_DEVICE_INPUT != 0 && d.flags & BASS_DEVICE_LOOPBACK == 0
                    }
            };
            devices.iter().position(|d| matches(d) && d.flags & BASS_DEVICE_DEFAULT != 0)
                .or_else(|| devices.iter().position(matches))
                .map(|p| p as i32)
        }
    };
    let dev_idx = match picked {
        Some(p) => p,
        None => {
            eprintln!(
                "no {} WASAPI device found (use --list to see all devices)",
                if want_loopback { "enabled loopback" } else { "enabled microphone" }
            );
            std::process::exit(1);
        }
    };
    let dev = &devices[dev_idx as usize];
    println!(
        "using device [{}]: {} ({} Hz, {} ch{})",
        dev_idx,
        device_name(dev),
        dev.mixfreq,
        dev.mixchans,
        if want_loopback { ", loopback" } else { "" }
    );

    // Initialize BASS (required before the WASAPI plugin).
    // SAFETY: BASS_Init with NULL window is valid; errors are checked below.
    let init_res = unsafe { (bass.init)(-1, 44100, 0, std::ptr::null_mut(), std::ptr::null()) };
    if init_res == 0 {
        let code = unsafe { (bass.error_get_code)() };
        if code != 14 {
            // 14 = already initialized; anything else is fatal.
            eprintln!("BASS_Init failed (error {code})");
            std::process::exit(1);
        }
    }

    unsafe { SetConsoleCtrlHandler(Some(on_ctrl_c), 1) };

    // SAFETY: wasapi_proc is a valid extern "system" fn; user pointer unused (state is global).
    let init_ok = unsafe {
        (bass.wasapi_init)(
            dev_idx,
            0, // freq: device mix rate
            0, // chans: device mix channels
            BASS_WASAPI_AUTOFORMAT | BASS_WASAPI_BUFFER,
            0.5, // buffer seconds
            0.05, // period seconds
            Some(wasapi_proc),
            std::ptr::null_mut(),
        )
    } != 0;
    if !init_ok {
        let code = unsafe { (bass.error_get_code)() };
        eprintln!("BASS_WASAPI_Init failed (BASS error {code})");
        unsafe { (bass.free)() };
        std::process::exit(1);
    }

    let mut info = WasapiInfo {
        initflags: 0,
        freq: 0,
        chans: 0,
        format: 0,
        buflen: 0,
        volmax: 0.0,
        volmin: 0.0,
        volstep: 0.0,
    };
    // SAFETY: GetInfo writes into a valid struct; init succeeded above.
    unsafe { (bass.wasapi_get_info)(&mut info) };
    let chans = info.chans.max(1) as usize;
    if info.format != WASAPI_FORMAT_FLOAT && info.format != WASAPI_FORMAT_16BIT {
        eprintln!(
            "unexpected sample format {} (expected float or 16-bit)",
            info.format
        );
        unsafe { (bass.wasapi_free)() };
        unsafe { (bass.free)() };
        std::process::exit(1);
    }
    let is_float = info.format == WASAPI_FORMAT_FLOAT;
    FORMAT_FLOAT.store(is_float, Ordering::Relaxed);

    // SAFETY: WASAPI is initialized.
    if unsafe { (bass.wasapi_start)() } == 0 {
        eprintln!("BASS_WASAPI_Start failed");
        unsafe { (bass.wasapi_free)() };
        unsafe { (bass.free)() };
        std::process::exit(1);
    }

    let source = if want_loopback { "system mix (loopback)" } else { "microphone" };
    println!(
        "recording {source} at {} Hz / {} ch -> {} (Ctrl+C to stop early)",
        info.freq,
        chans,
        out.display()
    );

    let start = Instant::now();
    let mut last_tick = 0u64;
    while !STOPPED.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        let elapsed = start.elapsed().as_secs();
        if elapsed > last_tick {
            last_tick = elapsed;
            let n = SAMPLES.get().map(|m| m.lock().unwrap().len()).unwrap_or(0) / chans;
            println!("  {elapsed}s captured (~{n} samples/ch)");
        }
        if seconds > 0 && elapsed >= seconds {
            break;
        }
    }
    STOPPED.store(true, Ordering::Relaxed);
    // SAFETY: capture was started above.
    unsafe { (bass.wasapi_stop)(1) };
    std::thread::sleep(Duration::from_millis(150));
    unsafe { (bass.wasapi_free)() };
    unsafe { (bass.free)() };

    let raw = SAMPLES.get().map(|m| m.lock().unwrap().clone()).unwrap_or_default();
    if raw.is_empty() {
        eprintln!("no audio captured");
        std::process::exit(1);
    }
    let mono = downmix_mono(&raw, chans);
    let resampled = resample(&mono, info.freq, rate);
    let samples = float_to_i16(&resampled);
    let secs = samples.len() as f64 / rate as f64;
    println!("captured {secs:.1}s of audio ({} samples)", samples.len());

    if let Err(e) = write_wav(&out, &samples, rate) {
        eprintln!("cannot write {}: {e}", out.display());
        std::process::exit(1);
    }
    println!("wrote {}", out.display());
    println!(
        "next: tinyasr-cli.exe -m <model> -l en -o transcript.txt {}",
        out.display()
    );
}