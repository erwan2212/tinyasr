// tinyasr-chat: talk to a local llama-server over your voice.
//
// Captures the microphone (or the system mix / loopback) with BASS + BASSWASAPI
// (same approach as tinyasr-capture), transcribes live with the tinyasr library,
// and sends each finished sentence (detected at the end of a turn / pause) to a
// llama.cpp-compatible server (OpenAI /v1/chat/completions), printing the reply.
// Conversation history is kept so the model sees the chat, not isolated sentences.
//
// Usage:
//   tinyasr-chat -l <lang> --server http://192.168.1.238:8081 [options]
//
// The client-side language (-l, e.g. "fr") selects the ASR language and has
// nothing to do with the llama-server model (qwen, etc.), which is set with
// --model-name and never derived from the language.
//
// Options:
//   -l, --lang <code>      ASR language code (e.g. "fr"). Default: en.
//   --server <url>         llama-server base URL (e.g. http://192.168.1.238:8081). Required.
//       --model-name <n>   llama-server model name (optional; if unset, the first
//                          model served by the server is used — llama.cpp's model
//                          router rejects requests without an explicit model).
//   --mic                  capture the microphone (default).
//   --loopback             capture the system mix (what is playing) instead.
//   --list-devices         list WASAPI audio devices and exit.
//   --list-server-models   list models served by the llama server and exit.
//   -d, --device N         WASAPI device index (from --list).
//   --system <text>        system prompt for the chat.
//   --max-history <n>      number of past turns kept in context (default 20).
//   --no-send              transcribe and print, but do not send to the server.
//   --beam <n>             beam width (default 4; 1 = fastest).
//   --threads <n>          worker threads (default: all cores).
//   -h, --help             show this help.
//
// Requires bass.dll and basswasapi.dll next to the executable.

use std::ffi::{c_void, CStr, CString};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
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
    fn GetStdHandle(nStdHandle: u32) -> *mut c_void;
    fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
    fn SetConsoleMode(hConsoleHandle: *mut c_void, dwMode: u32) -> i32;
    fn GetLocalTime(lpsystemtime: *mut SystemTimeRaw) -> i32;
}

#[repr(C)]
struct SystemTimeRaw {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

/// True when stdout is a console that understands ANSI escape sequences
/// (we enable virtual terminal processing on Windows when possible).
/// When false, the spinner is skipped entirely and messages print plainly.
fn ansi_supported() -> bool {
    #[cfg(windows)]
    {
        unsafe {
            let h = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut mode = 0u32;
            if GetConsoleMode(h, &mut mode) == 0 {
                return false; // redirected / not a console
            }
            if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
                return true;
            }
            SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
        }
    }
    #[cfg(not(windows))]
    {
        std::io::IsTerminal::is_terminal(&std::io::stdout())
    }
}

/// Local time as hh:mm:ss (via GetLocalTime on Windows; no extra deps).
fn timestamp() -> String {
    #[cfg(windows)]
    {
        let mut st = SystemTimeRaw {
            year: 0, month: 0, day_of_week: 0, day: 0,
            hour: 0, minute: 0, second: 0, milliseconds: 0,
        };
        if unsafe { GetLocalTime(&mut st) } != 0 {
            return format!("{:02}:{:02}:{:02}", st.hour, st.minute, st.second);
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}", (now / 3600) % 24, (now / 60) % 60, now % 60)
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

/// Print one chat message, clearing the listening spinner line first and
/// redrawing it after (only when the terminal supports ANSI). All printing
/// goes through this helper (chat thread and capture spinner share the same
/// stdout lock) so output never interleaves.
fn chat_print(out: &Mutex<std::io::Stdout>, ansi: bool, msg: &str) {
    let mut o = out.lock().unwrap();
    if ansi {
        let _ = write!(o, "\r\x1b[2K{msg}\n");
    } else {
        let _ = writeln!(o, "{msg}");
    }
    let _ = o.flush();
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
            return Err(format!("cannot load {name:?} (place it next to tinyasr-chat.exe)"));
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

fn device_name(info: &WasapiDeviceInfo) -> String {
    // SAFETY: name is a NUL-terminated C string owned by BASS.
    unsafe { CStr::from_ptr(info.name) }.to_string_lossy().into_owned()
}

#[allow(dead_code)]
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
        "tinyasr-chat: talk to a local llama-server over your voice.\n\n\
         Usage: tinyasr-chat -m <asr.tzf.gz> -l <lang> --server <url> [options]\n\n\
         Client side (ASR):\n\
         \x20 -m, --model <path>      ASR recognizer model (.tzf/.tzf.gz)  required\n\
         \x20 -l, --lang <code>       ASR language code (default: en)\n\n\
         Server side (llama-server):\n\
         \x20     --server <url>      llama-server URL (e.g. http://192.168.1.238:8081)  required\n\
         \x20     --model-name <n>    llama-server model name (optional; defaults to the first model the server serves)\n\
\n\
         Audio and chat options:\n\"
         \x20     --mic               capture the microphone (default)\n\
         \x20     --loopback          capture the system mix instead\n\
         \x20 --list-devices         list WASAPI audio devices and exit\n\
         \x20 --list-server-models   list models served by the llama server\n\
         \x20 -d, --device N          WASAPI device index (from --list-devices)\n\
         \x20     --system <text>     system prompt\n\
         \x20     --api-key <key>     API key sent as 'Authorization: Bearer <key>'\n\
         \x20                         (for llama-server --api-key / --api-key-file)\n\
         \x20     --no-tools          do not send the server's built-in tools\n\
         \x20                         (exec_shell_command, read_file, ...)\n\
         \x20     --max-history <n>   turns kept in context (default 20)\n\
         \x20 --tts-cmd <command>     speak replies, e.g. \"python ../say.py --lang fr --ack\"\n\
         \x20     --no-send           transcribe only, do not send\n\
         \x20     --beam <n>          beam width (default 4)\n\
         \x20     --threads <n>       worker threads\n\
         \x20 -h, --help              show this help\n\n\
         Each finished sentence (end of turn / pause) is sent to the server.\n\
         Ctrl+C to stop.\n"
    );
}

// ---- minimal HTTP client (no external crates) ----

/// POST `body` to `http://host:port/path` and return the response body.
/// When `api_key` is non-empty, an `Authorization: Bearer <key>` header is added.
fn http_post(server: &str, path: &str, body: &str, api_key: &str) -> Result<String, String> {
    // Accept "http://host:port", "http://host", or "host:port".
    let rest = server
        .strip_prefix("http://")
        .ok_or_else(|| format!("only http:// is supported for --server: {server}"))?;
    let (hostport, _) = match rest.rsplit_once('/') {
        Some((h, _)) => (h, ()),
        None => (rest, ()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p),
        None => (hostport, "80"),
    };
    let addr = format!("{host}:{port}");
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("cannot connect to {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    let auth = if api_key.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {api_key}\r\n")
    };
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {hostport}\r\n{auth}Content-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("send request: {e}"))?;
    stream.flush().ok();
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read response: {e}"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad response status: {status_line}"))?;
    // skip headers
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("read headers: {e}"))?;
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body = String::new();
    reader
        .read_to_string(&mut body)
        .map_err(|e| format!("read body: {e}"))?;
    if status >= 400 {
        return Err(format!("server returned HTTP {status}: {}", body.trim()));
    }
    Ok(body)
}

/// Minimal HTTP GET with proper body decoding (Content-Length and
/// chunked transfer-encoding), returns the response body.
fn http_get(server: &str, path: &str, api_key: &str) -> Result<String, String> {
    let rest = server
        .strip_prefix("http://")
        .ok_or_else(|| format!("only http:// is supported: {server}"))?;
    let (hostport, _) = match rest.rsplit_once('/') {
        Some((h, _)) => (h, ()),
        None => (rest, ()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p),
        None => (hostport, "80"),
    };
    let addr = format!("{host}:{port}");
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("cannot connect to {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    let auth = if api_key.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {api_key}\r\n")
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {hostport}\r\n{auth}Accept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("send request: {e}"))?;
    stream.flush().ok();
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read response: {e}"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad response status: {status_line}"))?;
    // parse headers: Content-Length and Transfer-Encoding
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("read headers: {e}"))?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| format!("bad header line: {line}"))?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.trim().parse().ok(),
            "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        // read chunked body: <hex-size>\r\n<data>\r\n ... 0\r\n\r\n
        loop {
            let mut size_line = String::new();
            reader
                .read_line(&mut size_line)
                .map_err(|e| format!("read chunk size: {e}"))?;
            let size_line = size_line.trim();
            // chunk extensions after ';' are ignored
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_hex, 16)
                .map_err(|_| format!("bad chunk size: {size_line}"))?;
            if size == 0 {
                break;
            }
            let mut chunk = vec![0u8; size];
            reader
                .read_exact(&mut chunk)
                .map_err(|e| format!("read chunk: {e}"))?;
            body.extend_from_slice(&chunk);
            // consume trailing CRLF
            let mut crlf = [0u8; 2];
            reader
                .read_exact(&mut crlf)
                .map_err(|e| format!("read chunk trailer: {e}"))?;
        }
    } else if let Some(len) = content_length {
        body.resize(len, 0);
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("read body: {e}"))?;
    } else {
        // no length info: read until EOF (Connection: close)
        reader
            .read_to_end(&mut body)
            .map_err(|e| format!("read body: {e}"))?;
    }
    if status >= 400 {
        return Err(format!(
            "server returned HTTP {status}: {}",
            String::from_utf8_lossy(&body).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Extract all `"id": "..."` strings from a `/v1/models` JSON response
/// (no JSON crate needed — scans for the key and reads the following string).
fn extract_model_ids(json: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut search = json;
    while let Some(pos) = search.find("\"id\"") {
        let after = &search[pos + 4..];
        let colon = match after.find(':') {
            Some(c) => c,
            None => break,
        };
        let after = after[colon + 1..].trim_start();
        if !after.starts_with('"') {
            search = after;
            continue;
        }
        let mut escaped = false;
        let mut end = None;
        for (k, c) in after[1..].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match c {
                '\\' => escaped = true,
                '"' => {
                    end = Some(k + 1);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        ids.push(after[1..end].to_string());
        search = &after[end..];
    }
    ids
}

/// Extract `"content"` from an OpenAI-style chat-completion JSON response
/// (non-streaming). Returns the concatenated text if streaming chunks were used.
fn extract_content(json: &str) -> Option<String> {
    let mut out = String::new();
    let mut search = json;
    loop {
        let Some(i) = search.find("\"content\"") else { break };
        let after = &search[i + "\"content\"".len()..];
        let Some(j) = after.find(':') else { break };
        let after = &after[j + 1..];
        let after = after.trim_start();
        if !after.starts_with('"') {
            // null or non-string content: skip this occurrence
            search = after;
            continue;
        }
        let mut escaped = false;
        let mut end = None;
        for (k, c) in after[1..].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match c {
                '\\' => escaped = true,
                '"' => {
                    end = Some(k + 1);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        // closing quote sits at index `end` in `after`; content is after[1..end]
        let raw = &after[1..end];
        // unescape JSON string escapes
        let mut s = String::new();
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some('"') => s.push('"'),
                    Some('\\') => s.push('\\'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                            s.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                        }
                    }
                    Some(other) => {
                        s.push('\\');
                        s.push(other);
                    }
                    None => break,
                }
            } else {
                s.push(c);
            }
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&s);
        search = &after[1 + end..];
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Find the value of a top-level-ish string field `"key"` in `json`.
/// Returns the unescaped string, or None if the field is absent or not a string.
fn find_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let i = json.find(&needle)?;
    let after = &json[i + needle.len()..];
    let j = after.find(':')?;
    let after = after[j + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let mut escaped = false;
    let mut end = None;
    for (k, c) in after[1..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => {
                end = Some(k + 1);
                break;
            }
            _ => {}
        }
    }
    let end = end?;
    Some(unescape_json(&after[1..end]))
}

/// Unescape a JSON string body (between the quotes).
fn unescape_json(raw: &str) -> String {
    let mut s = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => s.push('\n'),
                Some('t') => s.push('\t'),
                Some('r') => s.push('\r'),
                Some('"') => s.push('"'),
                Some('\\') => s.push('\\'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                        s.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                    }
                }
                Some(other) => {
                    s.push('\\');
                    s.push(other);
                }
                None => break,
            }
        } else {
            s.push(c);
        }
    }
    s
}

/// Fetch the server's built-in tool definitions (`GET /tools`) and return
/// them as an OpenAI `tools` array fragment (without brackets). Empty string
/// when the server exposes no tools.
fn fetch_tools_fragment(server: &str, api_key: &str) -> String {
    let body = match http_get(server, "/tools", api_key) {
        Ok(b) => b,
        Err(_) => return String::new(), // server without /tools: stay silent
    };
    let mut tools = String::new();
    // each entry: {... "definition": {...} ...}; grab each "definition" object
    let mut search = body.as_str();
    while let Some(i) = search.find("\"definition\"") {
        let after = &search[i + "\"definition\"".len()..];
        let Some(j) = after.find('{') else { break };
        // match braces to find the object
        let mut depth = 0i32;
        let mut end = None;
        for (k, c) in after[j..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(k + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        if !tools.is_empty() {
            tools.push(',');
        }
        tools.push_str(&after[j..j + end]);
        search = &after[j + end..];
    }
    tools
}

/// Extract the first `tool_calls` entry from a chat completion response.
/// Returns (id, name, arguments-json). None when the reply has no tool call.
fn extract_tool_call(json: &str) -> Option<(String, String, String)> {
    let i = json.find("\"tool_calls\"")?;
    let after = &json[i + "\"tool_calls\"".len()..];
    let j = after.find('[')?;
    // first element object
    let k = after[j + 1..].find('{')? + j + 1;
    let mut depth = 0i32;
    let mut end = None;
    for (p, c) in after[k..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(k + p + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let obj = &after[k..end?];
    // "id" may appear after the function object; scan the whole entry
    let id = find_json_string(obj, "id").unwrap_or_default();
    let fn_obj_start = obj.find("\"function\"")?;
    let fn_after = &obj[fn_obj_start + "\"function\"".len()..];
    let brace = fn_after.find('{')?;
    let mut depth = 0i32;
    let mut fn_end = None;
    for (p, c) in fn_after[brace..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    fn_end = Some(brace + p + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let fn_obj = &fn_after[brace..fn_end?];
    let name = find_json_string(fn_obj, "name")?;
    let arguments = find_json_string(fn_obj, "arguments").unwrap_or_else(|| "{}".to_string());
    Some((id, name, arguments))
}

/// Collapse whitespace so a JSON string fits on one printed line.
fn json_oneline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Execute one built-in server tool locally. The tool definitions fetched from
/// `GET /tools` describe exactly what the server supports; here we implement
/// the shell/file tools on the machine running tinyasr-chat (the same host in
/// the common setup). Unknown tools get a clear error back to the model.
fn run_tool(name: &str, arguments: &str) -> String {
    match name {
        "exec_shell_command" => {
            let cmd = find_json_string(arguments, "command").unwrap_or_default();
            if cmd.is_empty() {
                return "error: missing 'command' argument".to_string();
            }
            // timeout argument (seconds, default 10, max 60)
            let timeout = arguments
                .find("\"timeout\"")
                .and_then(|i| {
                    let after = &arguments[i + "\"timeout\"".len()..];
                    after.find(':')?;
                    let digits: String = after[after.find(':')? + 1..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    digits.parse::<u64>().ok()
                })
                .unwrap_or(10)
                .min(60);
            let output = std::process::Command::new("cmd")
                .args(["/C", &cmd])
                .output();
            match output {
                Ok(o) => {
                    let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                    let err = String::from_utf8_lossy(&o.stderr);
                    if !err.trim().is_empty() {
                        if !s.is_empty() {
                            s.push('\n');
                        }
                        s.push_str(&format!("stderr: {err}"));
                    }
                    if s.trim().is_empty() {
                        s = format!("(no output, exit code {})", o.status.code().unwrap_or(-1));
                    }
                    // keep the model's context small
                    if s.len() > 16384 {
                        s.truncate(16384);
                        s.push_str("\n... (output truncated)");
                    }
                    let _ = timeout;
                    s
                }
                Err(e) => format!("error running command: {e}"),
            }
        }
        "read_file" => {
            let path = find_json_string(arguments, "path").unwrap_or_default();
            match std::fs::read_to_string(&path) {
                Ok(s) => {
                    if s.len() > 16384 {
                        format!("{}\n... (truncated)", &s[..16384])
                    } else {
                        s
                    }
                }
                Err(e) => format!("error reading {path}: {e}"),
            }
        }
        "get_info" => {
            format!("host: {}", std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown".into()))
        }
        other => format!("error: tool '{other}' is not implemented by this client"),
    }
}

fn gunzip_if_needed(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if path.extension().map(|e| e.eq_ignore_ascii_case("gz")).unwrap_or(false) {
        use std::io::Read;
        let mut d = flate2::read::GzDecoder::new(bytes.as_slice());
        let mut out = Vec::new();
        d.read_to_end(&mut out).map_err(|e| format!("cannot decompress {}: {e}", path.display()))?;
        Ok(out)
    } else {
        Ok(bytes)
    }
}

fn json_escape(s: &str) -> String {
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

/// One finished sentence to send to the chat server.
/// True while the TTS is playing: the capture loop then feeds silence to the
/// recognizer, so the assistant does not hear (and answer) itself.
static SPEAKING: AtomicBool = AtomicBool::new(false);

/// A long-running TTS process: one line of text on its stdin per reply, and it
/// prints one line on stdout when it has finished speaking.
struct Speaker {
    child: std::process::Child,
    input: std::process::ChildStdin,
    output: BufReader<std::process::ChildStdout>,
}

impl Speaker {
    fn start(command: &str) -> std::io::Result<Speaker> {
        use std::process::{Command, Stdio};
        #[cfg(windows)]
        let mut c = {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd");
            c.raw_arg(format!("/S /C \"{command}\""));
            c
        };
        #[cfg(not(windows))]
        let mut c = {
            let mut c = Command::new("sh");
            c.args(["-c", command]);
            c
        };
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Speaker { child, input, output })
    }

    /// Speak `text` and block until playback has finished.
    fn say(&mut self, text: &str) -> std::io::Result<()> {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        SPEAKING.store(true, Ordering::Relaxed);
        let result = (|| {
            writeln!(self.input, "{line}")?;
            self.input.flush()?;
            let mut ack = String::new();
            if self.output.read_line(&mut ack)? == 0 {
                return Err(std::io::Error::other("the TTS process exited"));
            }
            Ok(())
        })();
        // let the room echo die out before listening again
        std::thread::sleep(Duration::from_millis(300));
        SPEAKING.store(false, Ordering::Relaxed);
        result
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Turn {
    text: String,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut model: Option<std::path::PathBuf> = None;
    let mut list_devices = false;
    let mut list_server_models = false;
    let mut lang = "en".to_string();
    let mut server: Option<String> = None;
    let mut api_key = String::new(); // empty -> no Authorization header sent
    let mut tools = true; // send the server's built-in tools with each request
    let mut model_name = String::new(); // empty -> first model served by the server is used
    let mut mode: Option<bool> = None; // Some(true)=loopback, Some(false)=mic
    let mut device: Option<i32> = None;
    let mut system = String::new();
    let mut max_history: usize = 20;
    let mut send = true;
    let mut tts_cmd: Option<String> = None;
    let mut beam: Option<usize> = None;
    let mut threads: Option<usize> = None;

    let mut i = 0;
    while i < args.len() {
        macro_rules! next {
            ($name:expr) => {{
                i += 1;
                args.get(i).cloned().unwrap_or_else(|| {
                    eprintln!("{} needs a value", $name);
                    std::process::exit(1)
                })
            }};
        }
        let s = args[i].clone();
        match s.as_str() {
            // Client side: the ASR recognizer model and its language.
            "-m" | "--model" => model = Some(std::path::PathBuf::from(next!("--model"))),
            "-l" | "--lang" => lang = next!("--lang"),
            // Server side: never derived from the ASR model or language.
            "--server" => server = Some(next!("--server")),
            "--api-key" => api_key = next!("--api-key"),
            "--no-tools" => tools = false,
            "--model-name" => model_name = next!("--model-name"),
            "--mic" => mode = Some(false),
            "--loopback" => mode = Some(true),
            "--list-devices" => list_devices = true,
            "--list-server-models" => list_server_models = true,
            "-d" | "--device" => device = Some(next!("--device").parse().unwrap_or_else(|_| {
                eprintln!("--device needs a number");
                std::process::exit(1)
            })),
            "--system" => system = next!("--system"),
            "--max-history" => max_history = next!("--max-history").parse().unwrap_or_else(|_| {
                eprintln!("--max-history needs a number");
                std::process::exit(1)
            }),
            "--no-send" => send = false,
            "--tts-cmd" => tts_cmd = Some(next!("--tts-cmd")),
            "--beam" => beam = Some(next!("--beam").parse().unwrap_or_else(|_| {
                eprintln!("--beam needs a number");
                std::process::exit(1)
            })),
            "--threads" => threads = Some(next!("--threads").parse().unwrap_or_else(|_| {
                eprintln!("--threads needs a number");
                std::process::exit(1)
            })),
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

    // ---- BASS is needed even for --list (device enumeration) ----
    let bass = Bass::load().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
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

    if list_devices {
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

    if list_server_models {
        let server = server.ok_or_print("--server is required (see --help)");
        let body = http_get(&server, "/v1/models", &api_key).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        });
        println!("models served by {server}:");
        let ids = extract_model_ids(&body);
        if ids.is_empty() {
            eprintln!("(no models found — server returned: {})", body.trim());
        }
        for id in &ids {
            println!("  {id}");
        }
        return;
    }

    let model_path = model.ok_or_print("--model is required (see --help)");
    let server = server.ok_or_print("--server is required (see --help)");

    // ---- resolve the model name ----
    // llama.cpp's model router rejects requests without an explicit model, so when
    // --model-name is unset, pick the first model the server serves instead of omitting the field.
    if model_name.is_empty() {
        let body = http_get(&server, "/v1/models", &api_key).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        });
        let ids = extract_model_ids(&body);
        match ids.first() {
            Some(id) => {
                println!("no --model-name given; using '{}'", id);
                model_name = id.clone();
            }
            None => {
                eprintln!("server serves no models and --model-name was not given");
                std::process::exit(1);
            }
        }
    }

    // ---- load the ASR model ----
    let asr_bytes = gunzip_if_needed(&model_path).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let dir = model_path.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
    let vad_path = {
        let plain = dir.join("silero_vad.onnx");
        if plain.exists() {
            plain
        } else {
            dir.join("silero_vad.onnx.gz")
        }
    };
    let vad_bytes = gunzip_if_needed(&vad_path).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let mut models = tinyasr::Models::load(tinyasr::Files { asr: &asr_bytes, vad: &vad_bytes })
        .map_err(|e| format!("model load failed: {e}"))
        .unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        });
    if let Some(t) = threads {
        models.set_threads(t);
    }
    // Verify the language exists in the model.
    let langs = models.langs();
    if !langs.iter().any(|l| l.eq_ignore_ascii_case(&lang)) {
        eprintln!("language '{lang}' is not in the model (available: {})", langs.join(", "));
        std::process::exit(1);
    }

    // ---- pick the capture device ----
    let want_loopback = mode.unwrap_or(false);
    let picked = match device {
        Some(d) if (d as usize) < devices.len() => Some(d),
        Some(d) => {
            eprintln!("device index {d} out of range");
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
            devices
                .iter()
                .position(|d| matches(d) && d.flags & BASS_DEVICE_DEFAULT != 0)
                .or_else(|| devices.iter().position(matches))
                .map(|p| p as i32)
        }
    };
    let dev_idx = match picked {
        Some(p) => p,
        None => {
            eprintln!(
                "no {} WASAPI device found",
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

    // ---- initialize BASS + WASAPI ----
    let init_res = unsafe { (bass.init)(-1, 44100, 0, std::ptr::null_mut(), std::ptr::null()) };
    if init_res == 0 {
        let code = unsafe { (bass.error_get_code)() };
        if code != 14 {
            eprintln!("BASS_Init failed (error {code})");
            std::process::exit(1);
        }
    }
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl_c), 1) };

    let init_ok = unsafe {
        (bass.wasapi_init)(
            dev_idx,
            0,
            0,
            BASS_WASAPI_AUTOFORMAT | BASS_WASAPI_BUFFER,
            0.5,
            0.05,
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
    unsafe { (bass.wasapi_get_info)(&mut info) };
    let chans = info.chans.max(1) as usize;
    if info.format != WASAPI_FORMAT_FLOAT && info.format != WASAPI_FORMAT_16BIT {
        eprintln!("unexpected sample format {}", info.format);
        unsafe { (bass.wasapi_free)() };
        unsafe { (bass.free)() };
        std::process::exit(1);
    }
    FORMAT_FLOAT.store(info.format == WASAPI_FORMAT_FLOAT, Ordering::Relaxed);
    if unsafe { (bass.wasapi_start)() } == 0 {
        eprintln!("BASS_WASAPI_Start failed");
        unsafe { (bass.wasapi_free)() };
        unsafe { (bass.free)() };
        std::process::exit(1);
    }

    let source = if want_loopback { "system mix (loopback)" } else { "microphone" };
    println!("listening on {source} — speak; each finished sentence is sent to {server}");
    println!("(Ctrl+C to stop)\n");

    // ---- transcription pipeline ----
    // A background thread owns the Transcription session; the capture loop pushes
    // 16 kHz mono audio into it and receives finished sentences back on turn_tx.
    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let (turn_tx, turn_rx) = mpsc::channel::<Turn>();
    let beam_v = beam.unwrap_or(tinyasr::DEFAULT_BEAM);

    let asr_models = Arc::new(models);
    let worker = std::thread::spawn(move || {
        let mut t = match tinyasr::Transcription::new(&asr_models, &lang, beam_v) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("transcription init failed: {e}");
                return;
            }
        };
        // Emit one finished piece as a Turn (words -> text).
        let emit = |t: &mut tinyasr::Transcription, turn_tx: &mpsc::Sender<Turn>| {
            while let Some(words) = t.next() {
                if words.is_empty() {
                    continue;
                }
                let mut s = String::new();
                let mut first = true;
                for w in &words {
                    if w.join || first {
                        s.push_str(&w.text);
                    } else {
                        s.push(' ');
                        s.push_str(&w.text);
                    }
                    first = false;
                }
                let s = s.trim().to_string();
                if !s.is_empty() {
                    let _ = turn_tx.send(Turn { text: s });
                }
            }
        };
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(chunk) => t.push(&chunk),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // idle: nothing new to transcribe
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // end of capture: finish and drain the last pieces, so the
                    // sentence in progress is not lost when the user stops.
                    t.finish();
                    emit(&mut t, &turn_tx);
                    break;
                }
            }
            // drain all finished pieces available so far
            emit(&mut t, &turn_tx);
        }
    });

    // ---- chat output: one shared lock so all printing (chat thread, capture
    // spinner, error paths) is serialized. When the terminal supports ANSI, the
    // "listening" line is a single spinner line cleared/redrawn around every
    // message; otherwise messages print plainly with no spinner. ----
    let ansi = ansi_supported();
    let chat_out = Arc::new(Mutex::new(std::io::stdout()));
    let spinner_out = chat_out.clone();
    let chat_api_key = api_key.clone();
    // Ask the server which built-in tools it exposes (once) so the model can
    // actually call them, e.g. exec_shell_command to run tasklist.
    let tools_fragment = if tools {
        fetch_tools_fragment(&server, &api_key)
    } else {
        String::new()
    };
    if !tools_fragment.is_empty() {
        println!("server tools enabled (exec_shell_command, read_file, ...) — the model may run commands on THIS computer");
    }
    let tools_for_chat = tools_fragment.clone();
    let mut speaker = tts_cmd.and_then(|cmd| match Speaker::start(&cmd) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("cannot start the TTS command: {e}");
            None
        }
    });
    let chat = std::thread::spawn(move || {
        let mut history: Vec<(String, String)> = Vec::new(); // (user, assistant)
        if !send {
            // no-send mode: just print what was transcribed
            while let Ok(turn) = turn_rx.recv() {
                chat_print(&chat_out, ansi, &format!("[{}] [you] {}", timestamp(), turn.text));
            }
            return;
        }
        chat_print(&chat_out, ansi, "--- chat (replies below) ---");
        while let Ok(turn) = turn_rx.recv() {
            let text = &turn.text;
            chat_print(&chat_out, ansi, &format!("[{}] [you] {text}", timestamp()));

            // build messages: optional system + history + current user turn
            let mut messages = String::new();
            if !system.is_empty() {
                messages.push_str(&format!(
                    "{{\"role\": \"system\", \"content\": \"{}\"}},",
                    json_escape(&system)
                ));
            }
            for (u, a) in &history {
                messages.push_str(&format!(
                    "{{\"role\": \"user\", \"content\": \"{}\"}},",
                    json_escape(u)
                ));
                messages.push_str(&format!(
                    "{{\"role\": \"assistant\", \"content\": \"{}\"}},",
                    json_escape(a)
                ));
            }
            messages.push_str(&format!(
                "{{\"role\": \"user\", \"content\": \"{}\"}}",
                json_escape(text)
            ));

            // Send the turn, then run the tool-call loop: the model may ask the
            // server to execute a command / read a file (e.g. tasklist); we feed
            // the tool result back until it produces a plain answer.
            let mut final_reply: Option<String> = None;
            let mut tool_rounds = 0usize;
            while tool_rounds < 8 {
                let body = if model_name.is_empty() {
                    format!("{{\"messages\": [{messages}], \"stream\": false}}")
                } else {
                    format!(
                        "{{\"model\": \"{}\", \"messages\": [{messages}], \"stream\": false}}",
                        json_escape(&model_name)
                    )
                };
                let body = if tools_for_chat.is_empty() {
                    body
                } else {
                    // splice the tools array in before the closing brace
                    let body = body.trim_end();
                    let body = body.strip_suffix('}').unwrap_or(body);
                    format!("{body}, \"tools\": [{tools_for_chat}], \"tool_choice\": \"auto\"}}")
                };

                match http_post(&server, "/v1/chat/completions", &body, &chat_api_key) {
                    Ok(resp) => {
                        if let Some((id, name, arguments)) = extract_tool_call(&resp) {
                            tool_rounds += 1;
                            chat_print(
                                &chat_out,
                                ansi,
                                &format!("[{}] [tool] {name}({})", timestamp(), json_oneline(&arguments)),
                            );
                            let result = run_tool(&name, &arguments);
                            // assistant turn (tool call) + tool result turn
                            messages.push_str(&format!(
                                ",{{\"role\": \"assistant\", \"content\": null, \"tool_calls\": [{{\"id\": \"{}\", \"type\": \"function\", \"function\": {{\"name\": \"{}\", \"arguments\": \"{}\"}}}}]}}",
                                json_escape(&id),
                                json_escape(&name),
                                json_escape(&arguments)
                            ));
                            messages.push_str(&format!(
                                ",{{\"role\": \"tool\", \"tool_call_id\": \"{}\", \"content\": \"{}\"}}",
                                json_escape(&id),
                                json_escape(&result)
                            ));
                            continue;
                        }
                        match extract_content(&resp) {
                            Some(reply) => {
                                final_reply = Some(reply);
                                break;
                            }
                            None => {
                                final_reply = Some("(no content in server response)".to_string());
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        chat_print(&chat_out, ansi, &format!("[{}] server error: {e}", timestamp()));
                        break;
                    }
                }
            }

            if tool_rounds >= 8 {
                final_reply = Some("(stopped: too many tool rounds)".to_string());
            }
            if let Some(reply) = final_reply {
                chat_print(&chat_out, ansi, &format!("[{}] [llama] {reply}", timestamp()));
                if let Some(s) = speaker.as_mut() {
                    if let Err(e) = s.say(&reply) {
                        chat_print(&chat_out, ansi, &format!("[{}] TTS disabled: {e}", timestamp()));
                        speaker = None;
                    }
                }
                history.push((text.clone(), reply));
                if history.len() > max_history {
                    history.drain(0..history.len() - max_history);
                }
            }
        }
    });

    // ---- capture loop: push audio into the transcription thread ----
    let start = Instant::now();
    let mut last_tick = 0u64;
    let mut spin = 0usize;
    const FRAMES: [&str; 8] = ["|", "/", "-", "\\", "|", "/", "-", "\\"];
    loop {
        if STOPPED.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));

        // Take whatever the WASAPI callback accumulated.
        let raw = {
            let buf = SAMPLES.get_or_init(|| Mutex::new(Vec::new()));
            let mut buf = buf.lock().unwrap();
            if buf.is_empty() {
                continue;
            }
            std::mem::take(&mut *buf)
        };
        let mut mono = downmix_mono(&raw, chans);
        if SPEAKING.load(Ordering::Relaxed) {
            mono.fill(0.0);
        }
        let resampled = resample(&mono, info.freq, tinyasr::SAMPLE_RATE);
        if !resampled.is_empty() {
            if tx.send(resampled).is_err() {
                break;
            }
        }

        // animate the single-line listening spinner (ANSI terminals only)
        if ansi {
            let now_ms = start.elapsed().as_millis();
            if now_ms - last_tick as u128 >= 120 {
                last_tick = now_ms as u64;
                spin = (spin + 1) % FRAMES.len();
                let secs = start.elapsed().as_secs();
                let mut s = String::new();
                s.push_str(&format!("{} listening… {secs}s", FRAMES[spin]));
                // clear the previous spinner line, draw the new one
                let mut o = spinner_out.lock().unwrap();
                let _ = write!(o, "\r\x1b[2K{s}\x1b[0K");
                let _ = o.flush();
            }
        }
    }

    // wipe the spinner line before the threads drain and print the last messages
    if ansi {
        let mut o = spinner_out.lock().unwrap();
        let _ = write!(o, "\r\x1b[2K");
        let _ = o.flush();
    }

    STOPPED.store(true, Ordering::Relaxed);
    unsafe { (bass.wasapi_stop)(1) };
    std::thread::sleep(Duration::from_millis(150));
    unsafe { (bass.wasapi_free)() };
    unsafe { (bass.free)() };
    drop(tx); // tell the worker we're done

    // Wait for the worker to flush the last pieces, then let the chat thread
    // drain and exit (turn_tx is dropped when the worker ends).
    let _ = worker.join();
    let _ = chat.join();

    println!("done.");
}

trait OkOrPrint: private::Sealed {
    type Ok;
    fn ok_or_print(self, msg: &str) -> Self::Ok;
}

mod private {
    pub trait Sealed {}
    impl<T> Sealed for Option<T> {}
}

impl<T> OkOrPrint for Option<T> {
    type Ok = T;
    fn ok_or_print(self, msg: &str) -> T {
        match self {
            Some(v) => v,
            None => {
                eprintln!("{msg}");
                std::process::exit(1);
            }
        }
    }
}
