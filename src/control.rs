//! The player's control channel (#146): JSON lines in, JSON lines out, modelled on
//! mpv's `--input-ipc-server`.
//!
//! Commands arrive on a reader thread (stdin, a TCP client or a script file) and are
//! queued; the player applies them at the top of a frame, so the channel never
//! blocks the render thread. Replies and events go out through a writer thread.
//! Protocol version `PROTOCOL` is announced in the `hello` event; commands, their
//! fields and reply fields are part of the engine contract (semver) from version 1.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

/// The control protocol's version, announced in `hello` and in reports.
pub const PROTOCOL: u32 = 1;

/// Where commands come from.
#[derive(Clone, Debug, PartialEq)]
pub enum Transport {
    Stdio,
    /// `tcp:127.0.0.1:7777`: one client at a time; the next connection is served
    /// when the current one closes.
    Tcp(String),
}

impl Transport {
    pub fn parse(s: &str) -> anyhow::Result<Transport> {
        match s {
            "stdio" => Ok(Transport::Stdio),
            _ => match s.strip_prefix("tcp:") {
                Some(addr) if !addr.is_empty() => Ok(Transport::Tcp(addr.to_string())),
                _ => anyhow::bail!("--control must be \"stdio\" or \"tcp:<host>:<port>\""),
            },
        }
    }
}

/// What a `wait` waits for.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Until {
    /// Shaders compiled, textures loaded, buffers caught up and the frame drawn.
    Ready,
    /// The next successful reload after the wait started.
    Reloaded,
    /// The playhead reached `frame`.
    Frame,
    /// Playback stopped at the end of the film.
    End,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Play,
    Pause,
    Seek {
        t: Option<f64>,
        frame: Option<u64>,
    },
    /// Drag the timeline from `from` to `to` (seconds) over `duration` seconds, the
    /// way the timeline does it (scrub preview on, playback resumed after if it was on).
    Scrub {
        from: f64,
        to: f64,
        #[serde(default = "default_scrub")]
        duration: f64,
    },
    Wait {
        seconds: Option<f64>,
        until: Option<Until>,
        frame: Option<u64>,
        /// Seconds before a `until` wait fails (default 30).
        timeout: Option<f64>,
    },
    HideLayer {
        layer: String,
    },
    SoloLayer {
        layer: String,
    },
    ShowAll,
    /// The sub-frame preview (#176): turn it on or off, and/or set the adaptive cap
    /// (it keeps adapting from there while playing).
    Subframes {
        on: Option<bool>,
        cap: Option<u32>,
    },
    Screenshot {
        path: PathBuf,
    },
    Stats {
        #[serde(default)]
        reset: bool,
    },
    Reload,
    Resize {
        w: f32,
        h: f32,
    },
    /// Assert a stat (a name from `stats`, dotted for nested fields).
    Expect {
        stat: String,
        min: Option<f64>,
        max: Option<f64>,
    },
    Quit,
}

fn default_scrub() -> f64 {
    1.0
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Play => "play",
            Command::Pause => "pause",
            Command::Seek { .. } => "seek",
            Command::Scrub { .. } => "scrub",
            Command::Wait { .. } => "wait",
            Command::HideLayer { .. } => "hide_layer",
            Command::SoloLayer { .. } => "solo_layer",
            Command::ShowAll => "show_all",
            Command::Subframes { .. } => "subframes",
            Command::Screenshot { .. } => "screenshot",
            Command::Stats { .. } => "stats",
            Command::Reload => "reload",
            Command::Resize { .. } => "resize",
            Command::Expect { .. } => "expect",
            Command::Quit => "quit",
        }
    }
}

/// One command with the id its reply echoes.
#[derive(Clone, Debug)]
pub struct Request {
    pub id: Value,
    pub command: Command,
    /// The original line (for the report).
    pub line: String,
}

/// Parse one line. `Ok(None)` for blank lines and `#` / `//` comments.
pub fn parse_line(line: &str) -> Result<Option<Request>, (Value, String)> {
    let s = line.trim();
    if s.is_empty() || s.starts_with('#') || s.starts_with("//") {
        return Ok(None);
    }
    let mut v: Map<String, Value> = match serde_json::from_str(s) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return Err((Value::Null, "a command is a JSON object".into())),
        Err(e) => return Err((Value::Null, format!("not JSON: {e}"))),
    };
    let id = v.remove("id").unwrap_or(Value::Null);
    let fields = v.len();
    let command: Command = match serde_json::from_value(Value::Object(v)) {
        Ok(c) => c,
        Err(e) => return Err((id, e.to_string())),
    };
    let check = |ok: bool, msg: &str| if ok { Ok(()) } else { Err(msg.to_string()) };
    let valid = match &command {
        // serde's deny_unknown_fields doesn't reach unit variants of a tagged enum.
        Command::Play | Command::Pause | Command::ShowAll | Command::Reload | Command::Quit => {
            check(
                fields == 1,
                &format!("unknown field: `{}` takes no arguments", command.name()),
            )
        }
        Command::Seek { t, frame } => {
            check(t.is_some() != frame.is_some(), "seek takes `t` or `frame`")
        }
        Command::Scrub { duration, .. } => check(*duration >= 0.0, "scrub `duration` must be ≥ 0"),
        Command::Wait {
            seconds,
            until,
            frame,
            ..
        } => check(
            seconds.is_some() != until.is_some(),
            "wait takes `seconds` or `until`",
        )
        .and_then(|_| {
            check(
                (*until == Some(Until::Frame)) == frame.is_some(),
                "`frame` goes with `\"until\": \"frame\"`",
            )
        }),
        Command::Expect { min, max, .. } => check(
            min.is_some() || max.is_some(),
            "expect takes `min` and/or `max`",
        ),
        Command::Resize { w, h } => check(*w >= 64.0 && *h >= 64.0, "resize to at least 64x64"),
        _ => Ok(()),
    };
    match valid {
        Ok(()) => Ok(Some(Request {
            id,
            command,
            line: s.to_string(),
        })),
        Err(e) => Err((id, e)),
    }
}

/// Has a `wait until frame` started at loop count `loops0` reached `target`? The
/// playhead got there, or a loop film wrapped since (it passed every frame).
pub fn frame_reached(target: u64, frame: u64, loops0: u64, loops: u64) -> bool {
    loops > loops0 || frame >= target
}

/// Look up a dotted name (`gpu_ms.p95`) in a stats object.
pub fn lookup<'a>(stats: &'a Value, name: &str) -> Option<&'a Value> {
    name.split('.').try_fold(stats, |v, k| v.get(k))
}

/// Judge an `expect`: Ok(value) or Err(message). Booleans count as 0 / 1.
pub fn judge(stats: &Value, stat: &str, min: Option<f64>, max: Option<f64>) -> Result<f64, String> {
    let v = lookup(stats, stat).ok_or_else(|| format!("no stat named `{stat}`"))?;
    let v = v
        .as_f64()
        .or_else(|| v.as_bool().map(|b| f64::from(u8::from(b))))
        .ok_or_else(|| format!("`{stat}` isn't a number"))?;
    if let Some(lo) = min
        && v < lo
    {
        return Err(format!("{stat} = {v}, expected ≥ {lo}"));
    }
    if let Some(hi) = max
        && v > hi
    {
        return Err(format!("{stat} = {v}, expected ≤ {hi}"));
    }
    Ok(v)
}

/// p50 / p95 / max of a set of samples (empty: nulls).
pub fn percentiles(samples: impl IntoIterator<Item = f32>) -> Value {
    let mut v: Vec<f32> = samples.into_iter().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return json!({ "p50": null, "p95": null, "max": null, "n": 0 });
    }
    v.sort_by(f32::total_cmp);
    let at = |p: f32| v[((v.len() - 1) as f32 * p).round() as usize];
    json!({ "p50": at(0.5), "p95": at(0.95), "max": v[v.len() - 1], "n": v.len() })
}

/// A step of a session, for the report.
struct Step {
    line: String,
    reply: Value,
    ms: f64,
}

/// The player's end of the channel.
pub struct Control {
    rx: Receiver<Incoming>,
    out: Option<Sender<String>>,
    report: Option<PathBuf>,
    steps: Vec<Step>,
    /// A script's commands ran out: quit once the last one finishes.
    script_done: bool,
    failed: bool,
    started: Instant,
    /// The TCP transport's bound address (port 0 picks one).
    #[cfg_attr(not(test), allow(dead_code))] // read by the tests
    pub addr: Option<std::net::SocketAddr>,
}

enum Incoming {
    Request(Request),
    /// A line that didn't parse: replied to at once, in order.
    Bad(Value, String),
    /// A script's end (or stdin closed).
    End,
}

impl Control {
    /// Start reading commands: from a transport, a script file, or both.
    /// `wake` is called after every line (to request a repaint).
    pub fn start(
        transport: Option<Transport>,
        script: Option<&Path>,
        report: Option<PathBuf>,
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> anyhow::Result<Control> {
        let (tx, rx) = channel();
        let mut out = None;
        let mut addr = None;
        if let Some(path) = script {
            let text = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("couldn't read {}: {e}", path.display()))?;
            // The whole script is parsed up front, so a typo fails before the window opens.
            let mut items = vec![];
            for (n, line) in text.lines().enumerate() {
                match parse_line(line) {
                    Ok(Some(r)) => items.push(Incoming::Request(r)),
                    Ok(None) => {}
                    Err((_, e)) => anyhow::bail!("{}:{}: {e}", path.display(), n + 1),
                }
            }
            for i in items {
                let _ = tx.send(i);
            }
            if transport.is_none() {
                let _ = tx.send(Incoming::End);
            }
        }
        match transport {
            None => {}
            Some(Transport::Stdio) => {
                let (otx, orx) = channel::<String>();
                std::thread::spawn(move || {
                    let mut o = std::io::stdout().lock();
                    for line in orx {
                        if writeln!(o, "{line}").and_then(|_| o.flush()).is_err() {
                            break;
                        }
                    }
                });
                out = Some(otx);
                let tx = tx.clone();
                let wake = wake.clone();
                std::thread::spawn(move || {
                    read_lines(std::io::stdin().lock(), &tx, &wake);
                    let _ = tx.send(Incoming::End);
                    wake();
                });
            }
            Some(Transport::Tcp(spec)) => {
                let listener = std::net::TcpListener::bind(&spec)
                    .map_err(|e| anyhow::anyhow!("--control tcp:{spec}: {e}"))?;
                addr = Some(listener.local_addr()?);
                eprintln!("control: listening on {}", listener.local_addr()?);
                let (otx, orx) = channel::<String>();
                let client: std::sync::Arc<std::sync::Mutex<Option<std::net::TcpStream>>> =
                    Default::default();
                let writer = client.clone();
                std::thread::spawn(move || {
                    for line in orx {
                        let mut c = writer.lock().unwrap();
                        if let Some(s) = c.as_mut()
                            && writeln!(s, "{line}").is_err()
                        {
                            *c = None;
                        }
                    }
                });
                out = Some(otx.clone());
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for stream in listener.incoming().flatten() {
                        let Ok(w) = stream.try_clone() else { continue };
                        *client.lock().unwrap() = Some(w);
                        let _ = otx.send(hello().to_string());
                        read_lines(BufReader::new(stream), &tx, &wake);
                    }
                });
            }
        }
        let c = Control {
            rx,
            out,
            report,
            steps: vec![],
            script_done: false,
            failed: false,
            started: Instant::now(),
            addr,
        };
        // TCP greets each client as it connects; a greeting queued here could reach the
        // first client too (if it connects before the writer thread handles it): two hellos.
        if c.addr.is_none() {
            c.send(&hello());
        }
        Ok(c)
    }

    fn send(&self, v: &Value) {
        if let Some(o) = &self.out {
            let _ = o.send(v.to_string());
        }
    }

    /// The next queued command, if any. Lines that didn't parse are answered here.
    pub fn next(&mut self) -> Option<Request> {
        loop {
            match self.rx.try_recv().ok()? {
                Incoming::Request(r) => return Some(r),
                Incoming::Bad(id, e) => {
                    self.failed = true;
                    let reply = json!({ "id": id, "ok": false, "error": e });
                    self.send(&reply);
                    self.steps.push(Step {
                        line: String::new(),
                        reply,
                        ms: 0.0,
                    });
                }
                Incoming::End => {
                    self.script_done = true;
                    return None;
                }
            }
        }
    }

    /// No more commands will come: the player should quit when idle.
    pub fn finished(&self) -> bool {
        self.script_done
    }

    /// Answer a request. `Ok(fields)` merges into `{"id", "ok": true}`.
    pub fn reply(&mut self, req: &Request, started: Instant, result: Result<Value, String>) {
        let mut reply = Map::new();
        reply.insert("id".into(), req.id.clone());
        match result {
            Ok(Value::Object(fields)) => {
                reply.insert("ok".into(), true.into());
                reply.extend(fields);
            }
            Ok(Value::Null) => {
                reply.insert("ok".into(), true.into());
            }
            Ok(v) => {
                reply.insert("ok".into(), true.into());
                reply.insert("value".into(), v);
            }
            Err(e) => {
                self.failed = true;
                reply.insert("ok".into(), false.into());
                reply.insert("error".into(), e.into());
            }
        }
        let reply = Value::Object(reply);
        self.send(&reply);
        self.steps.push(Step {
            line: req.line.clone(),
            reply,
            ms: started.elapsed().as_secs_f64() * 1000.0,
        });
    }

    /// Push an asynchronous event (`reloaded`, `compile_failed`, `context_lost`, `end`).
    pub fn event(&self, name: &str, fields: Value) {
        let mut v = Map::new();
        v.insert("event".into(), name.into());
        if let Value::Object(f) = fields {
            v.extend(f);
        }
        self.send(&Value::Object(v));
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Write `--report` (if asked for) with the final stats.
    pub fn write_report(&self, stats: Value) -> anyhow::Result<()> {
        let Some(path) = &self.report else {
            return Ok(());
        };
        let steps: Vec<Value> = self
            .steps
            .iter()
            .map(|s| json!({ "command": s.line, "reply": s.reply, "ms": s.ms }))
            .collect();
        let report = json!({
            "protocol": PROTOCOL,
            "ok": !self.failed,
            "seconds": self.started.elapsed().as_secs_f64(),
            "steps": steps,
            "stats": stats,
        });
        std::fs::write(path, serde_json::to_string_pretty(&report)? + "\n")
            .map_err(|e| anyhow::anyhow!("couldn't write {}: {e}", path.display()))?;
        eprintln!("wrote {}", path.display());
        Ok(())
    }
}

fn hello() -> Value {
    json!({ "event": "hello", "protocol": PROTOCOL, "version": env!("CARGO_PKG_VERSION") })
}

fn read_lines(r: impl BufRead, tx: &Sender<Incoming>, wake: &impl Fn()) {
    for line in r.lines() {
        let Ok(line) = line else { break };
        let item = match parse_line(&line) {
            Ok(Some(r)) => Incoming::Request(r),
            Ok(None) => continue,
            Err((id, e)) => Incoming::Bad(id, e),
        };
        if tx.send(item).is_err() {
            break;
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cmd(s: &str) -> Command {
        parse_line(s).unwrap().unwrap().command
    }

    /// A fresh scratch folder under target/tmp for one test.
    fn scratch(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/control")
            .join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Poll `next` until a request arrives (the reader runs on a thread).
    fn next_within(c: &mut Control, secs: u64) -> Option<Request> {
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            if let Some(r) = c.next() {
                return Some(r);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    fn read_json(r: &mut impl BufRead) -> Value {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    #[test]
    fn a_frame_wait_ends_at_the_frame_or_after_a_wrap() {
        assert!(!frame_reached(30, 29, 0, 0));
        assert!(frame_reached(30, 30, 0, 0));
        assert!(frame_reached(30, 31, 0, 0));
        // A loop film wrapped since the wait started: every frame was passed.
        assert!(frame_reached(30, 2, 0, 1));
        // Wraps before the wait started don't count (a bug: `loops() > 0`).
        assert!(!frame_reached(30, 2, 3, 3));
    }

    #[test]
    fn a_script_runs_in_order_then_ends_and_reports() {
        let d = scratch("script");
        let script = d.join("s.jsonl");
        std::fs::write(
            &script,
            "# comment\n{\"id\":1,\"cmd\":\"play\"}\n\n// another\n{\"id\":2,\"cmd\":\"stats\"}\n{\"cmd\":\"quit\"}\n",
        )
        .unwrap();
        let report = d.join("r.json");
        let mut c = Control::start(None, Some(&script), Some(report.clone()), || {}).unwrap();
        let names: Vec<_> = std::iter::from_fn(|| c.next()).collect();
        assert_eq!(
            names.iter().map(|r| r.command.name()).collect::<Vec<_>>(),
            ["play", "stats", "quit"]
        );
        assert!(c.finished(), "a script ends after its last command");
        assert!(c.next().is_none());
        let t = Instant::now();
        c.reply(&names[0], t, Ok(Value::Null));
        c.reply(&names[1], t, Ok(json!({ "drops": 0 })));
        assert!(!c.failed());
        c.reply(&names[2], t, Err("boom".into()));
        assert!(c.failed());
        c.write_report(json!({ "frames_rendered": 3 })).unwrap();
        let r: Value = serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(r["protocol"], json!(PROTOCOL));
        assert_eq!(r["ok"], json!(false));
        assert_eq!(r["stats"]["frames_rendered"], json!(3));
        let steps = r["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["command"], json!("{\"id\":1,\"cmd\":\"play\"}"));
        assert_eq!(steps[0]["reply"], json!({ "id": 1, "ok": true }));
        assert_eq!(
            steps[1]["reply"],
            json!({ "id": 2, "ok": true, "drops": 0 })
        );
        assert_eq!(
            steps[2]["reply"],
            json!({ "id": null, "ok": false, "error": "boom" })
        );
        assert!(steps.iter().all(|s| s["ms"].as_f64().is_some()));
    }

    #[test]
    fn a_bad_script_fails_at_start_with_its_line() {
        let d = scratch("bad-script");
        let script = d.join("s.jsonl");
        std::fs::write(&script, "{\"cmd\":\"play\"}\n# ok\n{\"cmd\":\"seek\"}\n").unwrap();
        let e = Control::start(None, Some(&script), None, || {})
            .err()
            .unwrap();
        let e = format!("{e:#}");
        assert!(
            e.contains("s.jsonl:3:") && e.contains("`t` or `frame`"),
            "{e}"
        );
        let e = Control::start(None, Some(&d.join("none.jsonl")), None, || {})
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("couldn't read"));
    }

    #[test]
    fn no_report_asked_writes_nothing() {
        let d = scratch("no-report");
        let script = d.join("s.jsonl");
        std::fs::write(&script, "{\"cmd\":\"quit\"}\n").unwrap();
        let c = Control::start(None, Some(&script), None, || {}).unwrap();
        c.write_report(json!({})).unwrap();
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    }

    #[test]
    fn replies_merge_objects_and_wrap_other_values() {
        let d = scratch("replies");
        let script = d.join("s.jsonl");
        std::fs::write(&script, "{\"id\":\"x\",\"cmd\":\"stats\"}\n").unwrap();
        let report = d.join("r.json");
        let mut c = Control::start(None, Some(&script), Some(report.clone()), || {}).unwrap();
        let r = c.next().unwrap();
        c.reply(&r, Instant::now(), Ok(json!(4.5)));
        c.write_report(Value::Null).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(
            v["steps"][0]["reply"],
            json!({ "id": "x", "ok": true, "value": 4.5 })
        );
    }

    #[test]
    fn tcp_round_trips_and_serves_the_next_client() {
        let woke = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = woke.clone();
        let mut c = Control::start(
            Some(Transport::Tcp("127.0.0.1:0".into())),
            None,
            None,
            move || {
                w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
        )
        .unwrap();
        let addr = c.addr.expect("a bound address");
        for client in 0..2 {
            let s = std::net::TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            let hello = read_json(&mut r);
            assert_eq!(hello["event"], json!("hello"), "client {client}");
            assert_eq!(hello["protocol"], json!(PROTOCOL));

            writeln!(w, "{{\"id\":{client},\"cmd\":\"seek\",\"frame\":9}}").unwrap();
            let req = next_within(&mut c, 10).expect("the command arrives");
            assert_eq!(
                req.command,
                Command::Seek {
                    t: None,
                    frame: Some(9)
                }
            );
            c.reply(&req, Instant::now(), Ok(json!({ "frame": 9 })));
            assert_eq!(
                read_json(&mut r),
                json!({ "id": client, "ok": true, "frame": 9 })
            );

            // A bad line is answered by `next` with its id, and marks the session failed.
            writeln!(w, "{{\"id\":\"bad\",\"cmd\":\"fly\"}}").unwrap();
            let (until, steps) = (Instant::now() + Duration::from_secs(10), c.steps.len());
            while c.steps.len() == steps && Instant::now() < until {
                assert!(c.next().is_none());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(c.failed());
            let bad = read_json(&mut r);
            assert_eq!(
                (bad["id"].clone(), bad["ok"].clone()),
                (json!("bad"), json!(false))
            );

            c.event("reloaded", json!({ "reloads": 1 }));
            assert_eq!(
                read_json(&mut r),
                json!({ "event": "reloaded", "reloads": 1 })
            );
            // Dropping both halves closes the connection: the next client is served.
        }
        assert!(woke.load(std::sync::atomic::Ordering::Relaxed) >= 4);
        assert!(
            !c.finished(),
            "a TCP channel doesn't end when a client leaves"
        );
    }

    /// A client that connects at once gets exactly one hello (the startup greeting is
    /// stdio's; a queued one used to reach a fast first client as a second hello).
    #[test]
    fn tcp_greets_a_fast_first_client_once() {
        for _ in 0..200 {
            let c = Control::start(
                Some(Transport::Tcp("127.0.0.1:0".into())),
                None,
                None,
                || {},
            )
            .unwrap();
            let s = std::net::TcpStream::connect(c.addr.unwrap()).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            assert_eq!(read_json(&mut r)["event"], json!("hello"));
            // On the reader's own handle: a cloned socket keeps its own timeout on Windows.
            r.get_ref()
                .set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            let mut line = String::new();
            let extra = r.read_line(&mut line);
            assert!(
                extra.is_err() || line.is_empty(),
                "a second line after hello: {line:?}"
            );
        }
    }

    #[test]
    fn tcp_reports_an_address_it_cant_bind() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let spec = format!("127.0.0.1:{}", taken.local_addr().unwrap().port());
        let e = Control::start(Some(Transport::Tcp(spec.clone())), None, None, || {})
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains(&format!("tcp:{spec}")));
    }

    #[test]
    fn parses_commands_and_ids() {
        let r = parse_line(r#"{"id": 7, "cmd": "seek", "t": 1.5}"#)
            .unwrap()
            .unwrap();
        assert_eq!(r.id, json!(7));
        assert_eq!(
            r.command,
            Command::Seek {
                t: Some(1.5),
                frame: None
            }
        );
        assert_eq!(cmd(r#"{"cmd":"play"}"#), Command::Play);
        assert_eq!(
            cmd(r#"{"cmd":"scrub","from":0,"to":2}"#),
            Command::Scrub {
                from: 0.0,
                to: 2.0,
                duration: 1.0
            }
        );
        assert_eq!(
            cmd(r#"{"cmd":"wait","until":"frame","frame":12}"#),
            Command::Wait {
                seconds: None,
                until: Some(Until::Frame),
                frame: Some(12),
                timeout: None
            }
        );
        assert_eq!(cmd(r#"{"cmd":"stats"}"#), Command::Stats { reset: false });
        assert_eq!(
            cmd(r#"{"cmd":"subframes","on":true}"#),
            Command::Subframes {
                on: Some(true),
                cap: None
            }
        );
        assert!(parse_line("  # a comment").unwrap().is_none());
        assert!(parse_line("// another").unwrap().is_none());
        assert!(parse_line("").unwrap().is_none());
    }

    #[test]
    fn refuses_bad_commands_with_their_id() {
        for (line, wants) in [
            (r#"{"id":"a","cmd":"dance"}"#, "unknown variant"),
            (r#"{"id":"a","cmd":"play","speed":2}"#, "unknown field"),
            (r#"{"id":"a","cmd":"seek"}"#, "`t` or `frame`"),
            (
                r#"{"id":"a","cmd":"seek","t":1,"frame":2}"#,
                "`t` or `frame`",
            ),
            (r#"{"id":"a","cmd":"wait"}"#, "`seconds` or `until`"),
            (
                r#"{"id":"a","cmd":"wait","until":"frame"}"#,
                "`frame` goes with",
            ),
            (
                r#"{"id":"a","cmd":"expect","stat":"x"}"#,
                "`min` and/or `max`",
            ),
        ] {
            let (id, e) = parse_line(line).unwrap_err();
            assert_eq!(id, json!("a"), "{line}");
            assert!(e.contains(wants), "{line}: {e}");
        }
        assert!(parse_line("[1]").unwrap_err().1.contains("JSON object"));
        assert!(parse_line("{nope").unwrap_err().1.contains("not JSON"));
    }

    #[test]
    fn transports() {
        assert_eq!(Transport::parse("stdio").unwrap(), Transport::Stdio);
        assert_eq!(
            Transport::parse("tcp:127.0.0.1:7777").unwrap(),
            Transport::Tcp("127.0.0.1:7777".into())
        );
        assert!(Transport::parse("pipe").is_err());
        assert!(Transport::parse("tcp:").is_err());
    }

    #[test]
    fn expect_judges_dotted_stats() {
        let s = json!({ "drops": 0, "gpu_ms": { "p95": 12.5 }, "renderer": "x" });
        assert_eq!(judge(&s, "drops", None, Some(0.0)), Ok(0.0));
        assert_eq!(
            judge(&json!({ "playing": true }), "playing", Some(1.0), None),
            Ok(1.0)
        );
        assert!(
            judge(&s, "gpu_ms.p95", None, Some(10.0))
                .unwrap_err()
                .contains("≤ 10")
        );
        assert!(
            judge(&s, "gpu_ms.p95", Some(13.0), None)
                .unwrap_err()
                .contains("≥ 13")
        );
        assert!(
            judge(&s, "nope", None, Some(1.0))
                .unwrap_err()
                .contains("no stat")
        );
        assert!(
            judge(&s, "renderer", None, Some(1.0))
                .unwrap_err()
                .contains("isn't a number")
        );
    }

    #[test]
    fn percentiles_of_samples() {
        let p = percentiles((1..=100).map(|x| x as f32));
        assert_eq!(p["p50"], json!(51.0));
        assert_eq!(p["p95"], json!(95.0));
        assert_eq!(p["max"], json!(100.0));
        assert_eq!(percentiles([])["n"], json!(0));
    }
}
