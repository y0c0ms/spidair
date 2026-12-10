//! Connects to the browser view stream and prints every event as it arrives: `hello`, `status`, `caption`, `ack` and
//! `nav` lines, one each, with the time in milliseconds since the start. `hello` and `status` show `reason=stop|user`
//! while the operator has stopped the agent. Every second it prints frames/s, total and dropped frames.
//! Frames are saved as `<outdir>/<seq>.jpg`; `<outdir>/events.jsonl` gets one JSON line per caption, status and frame
//! (`{"elapsed_ms","ts","type","fields"}`; `ts` is the frame's capture time, or the local time for captions and status),
//! so a demo can pair frames with captions by timestamp. It sends nothing to the server (no stop, no resume).
//!
//! Usage: `view_dump --outdir DIR [--daemon-json PATH] [--seconds N]`
//! The daemon file defaults to `$HOME/.browsermcp/daemon.json` and must be mode 0600.

use std::error::Error;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use spidair_browser_view::{CaptionPhase, PauseReason, ViewClient, ViewEvent, read_daemon_info};

struct Args {
    outdir: PathBuf,
    daemon_json: PathBuf,
    seconds: Option<u64>,
}

fn value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next().ok_or_else(|| format!("{flag} needs a value"))
}

fn parse_args() -> Result<Args, String> {
    let mut outdir = None;
    let mut daemon_json = None;
    let mut seconds = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--outdir" => outdir = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--daemon-json" => daemon_json = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--seconds" => {
                let text = value(&mut args, &flag)?;
                seconds = Some(text.parse::<u64>().map_err(|err| format!("--seconds {text}: {err}"))?);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let outdir = outdir.ok_or("--outdir DIR is required")?;
    let daemon_json = if let Some(path) = daemon_json {
        path
    } else {
        let home = std::env::var_os("HOME").ok_or("HOME is not set; pass --daemon-json")?;
        PathBuf::from(home).join(".browsermcp").join("daemon.json")
    };
    Ok(Args {
        outdir,
        daemon_json,
        seconds,
    })
}

/// Milliseconds since the Unix epoch, now.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn phase_name(phase: CaptionPhase) -> &'static str {
    match phase {
        CaptionPhase::Start => "start",
        CaptionPhase::End => "end",
    }
}

/// `<elapsed_ms> caption <start|end> <text>`: the text is printed as given.
fn caption_line(elapsed_ms: u64, phase: CaptionPhase, text: &str) -> String {
    format!("{elapsed_ms} caption {} {text}", phase_name(phase))
}

fn reason_name(reason: PauseReason) -> &'static str {
    match reason {
        PauseReason::Stop => "stop",
        PauseReason::User => "user",
    }
}

/// `<elapsed_ms> <word> driving=<bool> tab=<id|none>[ reason=<stop|user>]`, for `hello` and `status`.
fn state_line(word: &str, elapsed_ms: u64, driving: bool, tab_id: Option<u64>, reason: Option<PauseReason>) -> String {
    let tab = tab_id.map_or_else(|| "none".to_owned(), |id| id.to_string());
    let reason = reason.map_or_else(String::new, |r| format!(" reason={}", reason_name(r)));
    format!("{elapsed_ms} {word} driving={driving} tab={tab}{reason}")
}

/// `<elapsed_ms> ack id=<id> ok=<bool>[ error=<text>]`.
fn ack_line(elapsed_ms: u64, id: u64, ok: bool, error: Option<&str>) -> String {
    let error = error.map_or_else(String::new, |e| format!(" error={e}"));
    format!("{elapsed_ms} ack id={id} ok={ok}{error}")
}

/// `<elapsed_ms> nav tab=<id|none> back=<bool> forward=<bool> url=<url>[ title=<title>]`.
fn nav_line(
    elapsed_ms: u64,
    tab_id: Option<u64>,
    url: &str,
    title: Option<&str>,
    can_back: bool,
    can_forward: bool,
) -> String {
    let tab = tab_id.map_or_else(|| "none".to_owned(), |id| id.to_string());
    let title = title.map_or_else(String::new, |t| format!(" title={t}"));
    format!("{elapsed_ms} nav tab={tab} back={can_back} forward={can_forward} url={url}{title}")
}

/// One events.jsonl line: `{"elapsed_ms", "ts", "type", "fields"}`.
fn json_line(elapsed_ms: u64, ts: u64, kind: &str, fields: &Value) -> String {
    json!({"elapsed_ms": elapsed_ms, "ts": ts, "type": kind, "fields": fields}).to_string()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = parse_args()?;
    let daemon = read_daemon_info(&args.daemon_json)?;
    std::fs::create_dir_all(&args.outdir)?;
    let mut log = BufWriter::new(std::fs::File::create(args.outdir.join("events.jsonl"))?);
    let url = format!("ws://127.0.0.1:{}/view", daemon.port);
    let mut client = ViewClient::connect(&url, &daemon.token).await?;

    let start = Instant::now();
    let elapsed = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let stop = tokio::time::sleep(Duration::from_secs(args.seconds.unwrap_or(365 * 24 * 3600)));
    tokio::pin!(stop);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.tick().await;
    let (mut window, mut total) = (0u64, 0u64);
    let mut second = 0u64;
    loop {
        tokio::select! {
            () = &mut stop => break,
            _ = tick.tick() => {
                second += 1;
                log.flush()?;
                println!("t={second}s frames/s={window} total={total} dropped={}", client.dropped_frames());
                window = 0;
            }
            event = client.next_event() => match event? {
                Some(ViewEvent::Frame(frame)) => {
                    std::fs::write(args.outdir.join(format!("{}.jpg", frame.seq)), &frame.jpeg)?;
                    let fields = json!({"seq": frame.seq, "width": frame.width, "height": frame.height, "dropped": client.dropped_frames()});
                    writeln!(log, "{}", json_line(elapsed(), frame.ts, "frame", &fields))?;
                    window += 1;
                    total += 1;
                }
                Some(ViewEvent::Caption { phase, text, tab_id }) => {
                    let at = elapsed();
                    println!("{}", caption_line(at, phase, &text));
                    let fields = json!({"phase": phase_name(phase), "text": text, "tab_id": tab_id});
                    writeln!(log, "{}", json_line(at, now_ms(), "caption", &fields))?;
                }
                Some(ViewEvent::Status { driving, tab_id, reason }) => {
                    let at = elapsed();
                    println!("{}", state_line("status", at, driving, tab_id, reason));
                    writeln!(log, "{}", json_line(at, now_ms(), "status", &json!({"driving": driving, "tab_id": tab_id})))?;
                }
                Some(ViewEvent::Hello { driving, tab_id, reason, .. }) => {
                    println!("{}", state_line("hello", elapsed(), driving, tab_id, reason));
                }
                Some(ViewEvent::Ack { id, ok, error }) => println!("{}", ack_line(elapsed(), id, ok, error.as_deref())),
                Some(ViewEvent::Picked { tab_id, ref_, css }) => {
                    println!("{} picked tab={tab_id:?} ref={ref_:?} css={css:?}", elapsed());
                }
                Some(ViewEvent::Nav { tab_id, url, title, can_back, can_forward }) => {
                    println!("{}", nav_line(elapsed(), tab_id, &url, title.as_deref(), can_back, can_forward));
                }
                None => {
                    println!("server closed the view");
                    break;
                }
            },
        }
    }
    log.flush()?;
    println!("done: {total} frames saved to {}", args.outdir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_prints_phase_and_text_as_given() {
        assert_eq!(
            caption_line(1500, CaptionPhase::Start, "Click \"Go\" — ok"),
            "1500 caption start Click \"Go\" — ok"
        );
        assert_eq!(caption_line(9, CaptionPhase::End, ""), "9 caption end ");
    }

    #[test]
    fn state_lines_show_driving_and_tab() {
        assert_eq!(
            state_line("status", 42, true, Some(7), None),
            "42 status driving=true tab=7"
        );
        assert_eq!(
            state_line("hello", 0, false, None, None),
            "0 hello driving=false tab=none"
        );
    }

    #[test]
    fn state_lines_show_the_pause_reason() {
        assert_eq!(
            state_line("hello", 5, false, Some(7), Some(PauseReason::Stop)),
            "5 hello driving=false tab=7 reason=stop"
        );
        assert_eq!(
            state_line("status", 6, false, None, Some(PauseReason::User)),
            "6 status driving=false tab=none reason=user"
        );
    }

    #[test]
    fn ack_and_nav_lines() {
        assert_eq!(ack_line(3, 9, true, None), "3 ack id=9 ok=true");
        assert_eq!(
            ack_line(4, 10, false, Some("no tab")),
            "4 ack id=10 ok=false error=no tab"
        );
        assert_eq!(
            nav_line(5, Some(7), "https://example.test/", Some("Example"), true, false),
            "5 nav tab=7 back=true forward=false url=https://example.test/ title=Example"
        );
        assert_eq!(
            nav_line(6, None, "about:blank", None, false, false),
            "6 nav tab=none back=false forward=false url=about:blank"
        );
    }

    #[test]
    fn json_lines_carry_time_type_and_fields() {
        let line = json_line(
            12,
            1_700_000_000_000,
            "caption",
            &json!({"phase": "start", "text": "hi"}),
        );
        let value: Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(value["elapsed_ms"], 12);
        assert_eq!(value["ts"], 1_700_000_000_000u64);
        assert_eq!(value["type"], "caption");
        assert_eq!(value["fields"]["text"], "hi");
    }
}
