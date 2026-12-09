//! context-ceiling - find the context size where a llama.cpp server stops working.
//!
//! `llama-bench` sweeps depth and reports speed. It does not tell you where the thing BREAKS, what
//! the failure looks like, or how much VRAM each step actually holds. That is the question this
//! answers: start a real `llama-server` at each context size, ask it for one completion, and record
//! what it cost and how it died.
//!
//! Every number here comes from the server's own timings and from sysfs. Nothing is estimated.
//!
//!     context-ceiling --bin ./llama-server --model m.gguf --contexts 16384,131072,262144
//!
//! No crates. One static binary. Linux (reads /sys/class/drm).

use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const UNIT: &str = "The quick brown fox jumps over the lazy dog. ";

struct Args {
    bin: String,
    model: String,
    mmproj: Option<String>,
    contexts: Vec<u32>,
    extra: Vec<String>,
    port: u16,
    probe_tokens: usize,
    timeout_s: u64,
    json: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        bin: String::new(),
        model: String::new(),
        mmproj: None,
        contexts: vec![16384, 32768, 65536, 131072],
        extra: vec![],
        port: 8099,
        probe_tokens: 4000,
        timeout_s: 240,
        json: false,
    };
    let v: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let need = |i: usize| -> Result<String, String> {
            v.get(i + 1).cloned().ok_or_else(|| format!("{} needs a value", v[i]))
        };
        match v[i].as_str() {
            "--bin" => { a.bin = need(i)?; i += 2; }
            "--model" => { a.model = need(i)?; i += 2; }
            "--mmproj" => { a.mmproj = Some(need(i)?); i += 2; }
            "--contexts" => {
                let s = need(i)?;
                a.contexts = s
                    .split(',')
                    .filter_map(|x| x.trim().parse::<u32>().ok())
                    .collect();
                if a.contexts.is_empty() {
                    return Err("--contexts parsed to nothing".into());
                }
                i += 2;
            }
            "--extra" => {
                let s = need(i)?;
                a.extra = s.split_whitespace().map(|x| x.to_string()).collect();
                i += 2;
            }
            "--port" => { a.port = need(i)?.parse().map_err(|_| "bad --port")?; i += 2; }
            "--probe-tokens" => { a.probe_tokens = need(i)?.parse().map_err(|_| "bad --probe-tokens")?; i += 2; }
            "--timeout" => { a.timeout_s = need(i)?.parse().map_err(|_| "bad --timeout")?; i += 2; }
            "--json" => { a.json = true; i += 1; }
            "-h" | "--help" => {
                println!("{}", HELP);
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if a.bin.is_empty() || a.model.is_empty() {
        return Err("--bin and --model are required".into());
    }
    Ok(a)
}

const HELP: &str = "\
context-ceiling - where does your llama.cpp server stop working?

  --bin <path>          llama-server binary                      (required)
  --model <path>        GGUF model                               (required)
  --mmproj <path>       multimodal projector, if any
  --contexts <list>     comma separated -c values   (default 16384,32768,65536,131072)
  --extra \"<flags>\"    extra server flags, quoted   (default none)
  --port <n>            port to use                              (default 8099)
  --probe-tokens <n>    approximate prompt size for the probe    (default 4000)
  --timeout <s>         seconds to wait for the server to come up (default 240)
  --json                machine readable output

For each context size it records: VRAM held across all GPUs, prompt tokens actually processed,
prefill and decode rate, and the failure text if the server did not come up.
";

/// VRAM in use across every DRM card, in bytes.
fn vram_used() -> Option<u64> {
    let dir = Path::new("/sys/class/drm");
    let entries = fs::read_dir(dir).ok()?;
    let mut total = 0u64;
    let mut seen = 0;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        // card0, card1, ... - never the connector entries like card1-DP-1
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let p = e.path().join("device/mem_info_vram_used");
        if let Ok(s) = fs::read_to_string(&p) {
            if let Ok(n) = s.trim().parse::<u64>() {
                total += n;
                seen += 1;
            }
        }
    }
    if seen == 0 { None } else { Some(total) }
}

fn http(port: u16, method: &str, path: &str, body: Option<&str>, timeout: Duration) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    let body = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).to_string();
    if !text.starts_with("HTTP/1.1 200") && !text.starts_with("HTTP/1.0 200") {
        return None;
    }
    Some(text)
}

/// Pull a number that follows `"key":` in a JSON blob. Enough for a known response shape, and
/// honest about it: returns None rather than guessing when the key is absent.
fn json_num(text: &str, key: &str) -> Option<f64> {
    let pat = format!("\"{key}\":");
    let at = text.find(&pat)? + pat.len();
    let rest = &text[at..];
    let start = rest.find(|c: char| c.is_ascii_digit() || c == '-')?;
    let tail = &rest[start..];
    let end = tail
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == 'e' || c == '+'))
        .unwrap_or(tail.len());
    tail[..end].parse::<f64>().ok()
}

fn log_tail(path: &str, n: usize) -> Vec<String> {
    let Ok(s) = fs::read_to_string(path) else { return vec![] };
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].iter().map(|x| x.to_string()).collect()
}

fn interesting(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("error") || l.contains("failed") || l.contains("assert") || l.contains("device lost")
}

fn spawn(a: &Args, ctx: u32) -> Result<(Child, String), String> {
    let log = format!("/tmp/context-ceiling-{ctx}.log");
    let f = File::create(&log).map_err(|e| format!("cannot create {log}: {e}"))?;
    let f2 = f.try_clone().map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&a.bin);
    cmd.arg("-m").arg(&a.model)
        .arg("-ngl").arg("99")
        .arg("-c").arg(ctx.to_string())
        .arg("--host").arg("127.0.0.1")
        .arg("--port").arg(a.port.to_string());
    if let Some(p) = &a.mmproj {
        cmd.arg("--mmproj").arg(p);
    }
    for x in &a.extra {
        cmd.arg(x);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::from(f)).stderr(Stdio::from(f2));
    let child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", a.bin))?;
    Ok((child, log))
}

fn wait_up(child: &mut Child, port: u16, timeout_s: u64, log: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_s);
    while Instant::now() < deadline {
        if http(port, "GET", "/health", None, Duration::from_secs(3)).is_some() {
            return Ok(());
        }
        if let Ok(Some(st)) = child.try_wait() {
            let tail: Vec<String> = log_tail(log, 200).into_iter().filter(|l| interesting(l)).collect();
            let msg = tail.last().cloned().unwrap_or_else(|| format!("{st}"));
            return Err(msg);
        }
        sleep(Duration::from_millis(700));
    }
    Err(format!("no answer on port {port} within {timeout_s}s"))
}

fn stop(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn main() {
    let a = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("context-ceiling: {e}\n\n{HELP}");
            std::process::exit(2);
        }
    };

    // ★ REFUSE IF THE PORT IS ALREADY IN USE. Without this, a server left running on the same port
    // answers /health for us, every step "succeeds" against a process we did not start, and the
    // table describes somebody else's model. Measured: a concurrent run made a deliberately broken
    // server binary report a normal-looking row instead of the start failure it should have shown.
    if TcpStream::connect_timeout(
        &format!("127.0.0.1:{}", a.port).parse().unwrap(),
        Duration::from_millis(400),
    )
    .is_ok()
    {
        eprintln!(
            "context-ceiling: something is already listening on port {}.\n\
             Refusing to run: it would answer our health checks and the results would describe\n\
             that process, not the server we start. Stop it, or pass a different --port.",
            a.port
        );
        std::process::exit(2);
    }

    let reps = (a.probe_tokens * 4 / UNIT.len()).max(1);
    let prompt = format!(
        "{}\n\nReply with one word.\n",
        UNIT.repeat(reps)
    );

    let base = vram_used();

    if !a.json {
        println!("context-ceiling  bin={}  model={}", a.bin, a.model);
        if let Some(b) = base {
            println!("baseline VRAM in use: {:.1} GiB", b as f64 / 1073741824.0);
        }
        println!();
        println!(
            "{:>9}  {:>9}  {:>9}  {:>10}  {:>10}  {}",
            "context", "VRAM GiB", "prompt_n", "prefill t/s", "decode t/s", "result"
        );
        println!("{}", "-".repeat(78));
    }

    let mut out = Vec::new();

    for &ctx in &a.contexts {
        let (mut child, log) = match spawn(&a, ctx) {
            Ok(x) => x,
            Err(e) => {
                println!("{:>9}  {}", ctx, e);
                continue;
            }
        };
        let started = Instant::now();
        let up = wait_up(&mut child, a.port, a.timeout_s, &log);
        let load_s = started.elapsed().as_secs_f64();

        let mut row = format!("{:>9}", ctx);
        let mut vram = None;
        let mut pn = None;
        let mut pp = None;
        let mut tg = None;
        let result;

        match up {
            Err(e) => {
                result = format!("did not start: {e}");
            }
            Ok(()) => {
                if let Some(v) = vram_used() {
                    vram = Some(v as f64 / 1073741824.0);
                }
                let body = format!(
                    "{{\"prompt\":{},\"n_predict\":32,\"temperature\":0.0,\"cache_prompt\":false}}",
                    json_str(&prompt)
                );
                match http(
                    a.port,
                    "POST",
                    "/completion",
                    Some(&body),
                    Duration::from_secs(a.timeout_s.max(120)),
                ) {
                    Some(resp) => {
                        pn = json_num(&resp, "prompt_n").map(|x| x as u64);
                        pp = json_num(&resp, "prompt_per_second");
                        tg = json_num(&resp, "predicted_per_second");
                        result = match (pp, tg) {
                            (Some(_), Some(_)) => "ok".to_string(),
                            _ => "answered without timings".to_string(),
                        };
                    }
                    None => {
                        let tail: Vec<String> =
                            log_tail(&log, 300).into_iter().filter(|l| interesting(l)).collect();
                        result = match tail.last() {
                            Some(l) => format!("decode failed: {}", l.trim()),
                            None => "decode failed (no error in log)".to_string(),
                        };
                    }
                }
            }
        }
        stop(child);

        if a.json {
            out.push(format!(
                "{{\"context\":{ctx},\"vram_gib\":{},\"prompt_n\":{},\"prefill_tps\":{},\"decode_tps\":{},\"load_s\":{load_s:.1},\"result\":{}}}",
                opt(vram), opt_u(pn), opt(pp), opt(tg), json_str(&result)
            ));
        } else {
            row.push_str(&format!(
                "  {:>9}  {:>9}  {:>10}  {:>10}  {}",
                vram.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
                pn.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                pp.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
                tg.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
                result
            ));
            println!("{row}");
        }
        let _ = fs::remove_file(&log);
    }

    if a.json {
        println!("{{\"tool\":\"context-ceiling\",\"version\":1,\"steps\":[{}]}}", out.join(","));
    }
}

fn opt(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "null".into())
}
fn opt_u(v: Option<u64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "null".into())
}
fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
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
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one piece of parsing that can silently mislead: a missing key must be None, not zero.
    #[test]
    fn json_num_reads_a_value_and_refuses_to_invent_one() {
        let doc = r#"{"timings":{"prompt_n":3557,"prompt_per_second":789.04,"predicted_per_second":34.9}}"#;
        assert_eq!(json_num(doc, "prompt_per_second"), Some(789.04));
        assert_eq!(json_num(doc, "predicted_per_second"), Some(34.9));
        // ★ a key that is absent must be None. Returning 0.0 here would print a real-looking
        // "0.0 t/s" instead of a dash, and a failed run would read as a slow one.
        assert_eq!(json_num(doc, "prompt_per_second_NOPE"), None);
    }

    #[test]
    fn json_num_handles_negative_and_exponent_forms() {
        assert_eq!(json_num(r#"{"a":-12.5}"#, "a"), Some(-12.5));
        assert_eq!(json_num(r#"{"a":1e3}"#, "a"), Some(1000.0));
    }

    #[test]
    fn vram_reader_returns_something_on_linux() {
        // not asserting a number - this box may have no amdgpu - only that it does not panic
        let _ = vram_used();
    }
}
