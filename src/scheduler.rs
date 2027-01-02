//! Background scheduler — periodically checks /usage, sets timer, auto-starts sessions.
//!
//! Runs in a dedicated thread, communicates with the UI via `mpsc` channels.

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

use crate::claude_runner::ClaudeRunner;
use crate::usage_parser::{self, UsageInfo};

// ── Events (scheduler → UI) ─────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum Event {
    /// /usage parsed successfully
    UsageChecked(UsageInfo),
    /// Timer target set for this time
    TimerSet(DateTime<Local>),
    /// No valid timer can be scheduled from the latest usage check
    TimerCleared,
    /// Claude responded to our test message
    MessageSent(String),
    /// Something went wrong
    Error(String),
    /// General log line
    Log(String),
    /// Currently running /usage check
    Checking,
}

// ── Commands (UI → scheduler) ────────────────────────────────────────────────

pub enum Command {
    Start,
    Stop,
    CheckNow,
    UpdateConfig {
        claude_path: String,
        model: String,
        message: String,
        check_interval_minutes: u32,
        cooldown_seconds: u32,
    },
    Quit,
}

// ── Public handle ────────────────────────────────────────────────────────────

pub struct Scheduler {
    pub cmd_tx: mpsc::Sender<Command>,
    pub event_rx: mpsc::Receiver<Event>,
}

impl Scheduler {
    /// Spawn the background scheduler thread.
    pub fn new(
        claude_path: String,
        model: String,
        message: String,
        check_interval_minutes: u32,
        cooldown_seconds: u32,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();

        thread::spawn(move || {
            scheduler_loop(
                cmd_rx,
                event_tx,
                claude_path,
                model,
                message,
                check_interval_minutes,
                cooldown_seconds,
            );
        });

        Self { cmd_tx, event_rx }
    }
}

// ── Decisions (no I/O, so they can be tested) ────────────────────────────────

/// How long a timer may be overdue and still fire. A reset can pass between two
/// checks; anything older is a stale or misread time.
const PAST_TOLERANCE_MINUTES: i64 = 5;

/// Shortest time between two automatic messages, whatever `/usage` says.
const MIN_MESSAGE_GAP: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// Send the message at this time
    SetTimer(DateTime<Local>),
    /// The reset is over for longer than the tolerance: wait for the next check
    StaleReset,
    /// No session is open: start one now
    StartNow,
    /// A session is open but its reset time is unknown: wait for the next check
    UnknownReset,
}

/// What to do with the result of a `/usage` check.
fn decide(
    reset: Option<DateTime<Local>>,
    session_percent: u32,
    cooldown: chrono::Duration,
    now: DateTime<Local>,
) -> Decision {
    match reset {
        // A reset clause on the session line means a session is active — schedule
        // for it, whatever the window length (session windows have been observed
        // at 5h and ~8h; don't assume one). The 24h cap guards against /usage
        // reporting the *weekly* reset on the session line, seen on older CLI
        // versions when no session was active.
        Some(reset) if reset - now <= chrono::Duration::hours(24) => {
            // Compare the timer, not the reset: with a long cooldown the timer
            // can still be ahead when the reset is already over.
            let target = reset + cooldown;
            if now - target > chrono::Duration::minutes(PAST_TOLERANCE_MINUTES) {
                Decision::StaleReset
            } else {
                Decision::SetTimer(target)
            }
        }
        // No reset clause at all can mean either a fresh window (0%) or a CLI
        // output format we do not understand yet. Only auto-start on 0%;
        // otherwise wait for a future check instead of spamming prompts.
        _ if session_percent > 0 => Decision::UnknownReset,
        _ => Decision::StartNow,
    }
}

/// Second guard, independent of the parser: may another message go out now?
fn message_allowed(last_message: Option<Instant>, now: Instant) -> bool {
    last_message.is_none_or(|last| now.saturating_duration_since(last) >= MIN_MESSAGE_GAP)
}

// ── Background loop ──────────────────────────────────────────────────────────

fn scheduler_loop(
    cmd_rx: mpsc::Receiver<Command>,
    tx: mpsc::Sender<Event>,
    mut claude_path: String,
    mut model: String,
    mut message: String,
    mut check_interval_minutes: u32,
    mut cooldown_seconds: u32,
) {
    let mut active = false;
    let mut force_check = false;
    let mut next_check = Instant::now();
    let mut timer_target: Option<DateTime<Local>> = None;
    let mut last_message: Option<Instant> = None;

    loop {
        // ── Drain pending commands ──
        loop {
            match cmd_rx.try_recv() {
                Ok(Command::Start) => {
                    active = true;
                    next_check = Instant::now(); // check immediately
                    emit(&tx, Event::Log("▶ Autonomous mode started".into()));
                }
                Ok(Command::Stop) => {
                    active = false;
                    timer_target = None;
                    emit(&tx, Event::Log("⏹ Stopped".into()));
                }
                Ok(Command::CheckNow) => {
                    force_check = true;
                }
                Ok(Command::UpdateConfig {
                    claude_path: cp,
                    model: m,
                    message: msg,
                    check_interval_minutes: ci,
                    cooldown_seconds: cs,
                }) => {
                    claude_path = cp;
                    model = m;
                    message = msg;
                    check_interval_minutes = ci;
                    cooldown_seconds = cs;
                    emit(&tx, Event::Log("✓ Configuration updated".into()));
                }
                Ok(Command::Quit) => return,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }

        {
            let now_instant = Instant::now();

            // ── Periodic /usage check (Check Now works even when stopped) ──
            if force_check || (active && now_instant >= next_check) {
                force_check = false;
                emit(&tx, Event::Checking);
                emit(&tx, Event::Log("📊 Checking /usage...".into()));

                let runner = ClaudeRunner::new(&claude_path);
                match runner.check_usage() {
                    Ok(output) => {
                        if let Some(info) = usage_parser::parse_usage(&output) {
                            let now = Local::now();
                            let reset = info.reset_time;
                            let cooldown = chrono::Duration::seconds(cooldown_seconds as i64);
                            let decision = decide(reset, info.session_percent, cooldown, now);
                            emit(&tx, Event::UsageChecked(info));

                            match decision {
                                Decision::SetTimer(target) => {
                                    timer_target = Some(target);
                                    emit(&tx, Event::TimerSet(target));
                                    emit(
                                        &tx,
                                        Event::Log(format!(
                                            "⏰ Reset: {} → Timer: {}",
                                            (target - cooldown).format("%H:%M"),
                                            target.format("%H:%M:%S")
                                        )),
                                    );
                                }
                                Decision::StaleReset => {
                                    timer_target = None;
                                    emit(&tx, Event::TimerCleared);
                                    emit(
                                        &tx,
                                        Event::Log(
                                            "⚠ Reset time is in the past — waiting for the next check"
                                                .into(),
                                        ),
                                    );
                                    crate::logger::log(&format!(
                                        "RAW /usage output with a past reset time:\n{}",
                                        output
                                    ));
                                }
                                Decision::UnknownReset if active => {
                                    timer_target = None;
                                    emit(&tx, Event::TimerCleared);
                                    emit(
                                        &tx,
                                        Event::Log(
                                            "⚠ Reset time not found — waiting for the next check"
                                                .into(),
                                        ),
                                    );
                                    crate::logger::log(&format!(
                                        "RAW /usage output without reset time:\n{}",
                                        output
                                    ));
                                }
                                Decision::StartNow if active => {
                                    emit(
                                        &tx,
                                        Event::Log(
                                            "💤 No active session — starting one now".into(),
                                        ),
                                    );
                                    // Fires in the timer check below
                                    timer_target = Some(now);
                                    emit(&tx, Event::TimerSet(now));
                                }
                                Decision::UnknownReset | Decision::StartNow => {
                                    emit(
                                        &tx,
                                        Event::Log(
                                            "💤 No active session (press Start to open one)".into(),
                                        ),
                                    );
                                }
                            }
                        } else {
                            // The CLI often prints an error (expired login, bad
                            // model, rate limit) instead of usage data. Surface a
                            // clear cause when we recognize one; otherwise stay generic.
                            let msg = usage_parser::classify_cli_error(&output)
                                .unwrap_or_else(|| "Could not parse usage output".into());
                            emit(&tx, Event::Error(msg));
                            // Full raw output goes to app.log; UI gets a preview
                            crate::logger::log(&format!("RAW /usage output:\n{}", output));
                            let preview: String = output.chars().take(200).collect();
                            emit(&tx, Event::Log(format!("Raw: {}", preview)));
                        }
                    }
                    Err(e) => {
                        // A non-zero exit also carries CLI error text — classify it too.
                        let msg = usage_parser::classify_cli_error(&e).unwrap_or(e);
                        emit(&tx, Event::Error(msg));
                    }
                }

                next_check = now_instant + Duration::from_secs(check_interval_minutes as u64 * 60);
            }

            // ── Timer check (only fires in autonomous mode) ──
            if let Some(target) = timer_target.filter(|_| active) {
                if Local::now() >= target && !message_allowed(last_message, Instant::now()) {
                    timer_target = None;
                    emit(&tx, Event::TimerCleared);
                    emit(
                        &tx,
                        Event::Log(format!(
                            "⚠ Message skipped: the last one was sent less than {} minutes ago",
                            MIN_MESSAGE_GAP.as_secs() / 60
                        )),
                    );
                } else if Local::now() >= target {
                    timer_target = None;
                    // Counts failed attempts too: they may have reached the service
                    last_message = Some(Instant::now());
                    emit(
                        &tx,
                        Event::Log("🤖 Session reset! Sending message...".into()),
                    );

                    let runner = ClaudeRunner::new(&claude_path);
                    match runner.send_message(&model, &message) {
                        Ok(response) => {
                            let preview: String = response.chars().take(150).collect();
                            emit(&tx, Event::MessageSent(preview));
                        }
                        Err(e) => {
                            emit(&tx, Event::Error(e));
                        }
                    }

                    // Re-check /usage shortly after sending message
                    next_check = Instant::now() + Duration::from_secs(60);
                }
            }
        }

        // Sleep 1 second between iterations to stay light on CPU
        thread::sleep(Duration::from_secs(1));
    }
}

/// Send an event to the UI and mirror it to the persistent file log,
/// so problems are diagnosable even while the window is hidden in the tray.
fn emit(tx: &mpsc::Sender<Event>, ev: Event) {
    let line = match &ev {
        Event::UsageChecked(i) => format!(
            "usage checked: session {}% · reset {:?} · week {:?}",
            i.session_percent, i.reset_time, i.week_percent
        ),
        Event::TimerSet(t) => format!("timer set → {}", t.format("%Y-%m-%d %H:%M:%S")),
        Event::TimerCleared => "timer cleared".into(),
        Event::MessageSent(r) => format!("message sent · response: {}", r),
        Event::Error(e) => format!("ERROR: {}", e),
        Event::Log(m) => m.clone(),
        Event::Checking => "checking /usage...".into(),
    };
    crate::logger::log(&line);
    let _ = tx.send(ev);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as Span, TimeZone};

    fn now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 7, 11, 12, 0, 0).unwrap()
    }

    fn decide_at(offset: Span, percent: u32, cooldown: Span) -> Decision {
        decide(Some(now() + offset), percent, cooldown, now())
    }

    #[test]
    fn future_reset_sets_the_timer_after_the_cooldown() {
        let cooldown = Span::seconds(30);
        assert_eq!(
            decide_at(Span::hours(3), 68, cooldown),
            Decision::SetTimer(now() + Span::hours(3) + cooldown)
        );
    }

    #[test]
    fn reset_that_just_passed_still_fires() {
        let reset = now() - Span::minutes(2);
        assert_eq!(
            decide(Some(reset), 68, Span::zero(), now()),
            Decision::SetTimer(reset)
        );
    }

    #[test]
    fn reset_long_past_never_sets_a_timer() {
        for (age, percent) in [
            (Span::minutes(6), 68),
            (Span::hours(3), 68),
            (Span::hours(3), 0),
        ] {
            assert_eq!(
                decide_at(-age, percent, Span::zero()),
                Decision::StaleReset,
                "{age}"
            );
        }
    }

    #[test]
    fn long_cooldown_is_not_mistaken_for_a_stale_reset() {
        let (reset, cooldown) = (now() - Span::minutes(6), Span::minutes(10));
        assert_eq!(
            decide(Some(reset), 68, cooldown, now()),
            Decision::SetTimer(reset + cooldown)
        );
    }

    #[test]
    fn reset_more_than_a_day_ahead_is_not_the_session_reset() {
        let ahead = Span::hours(25);
        assert_eq!(decide_at(ahead, 0, Span::zero()), Decision::StartNow);
        assert_eq!(decide_at(ahead, 40, Span::zero()), Decision::UnknownReset);
    }

    #[test]
    fn missing_reset_starts_a_session_only_at_zero_percent() {
        assert_eq!(decide(None, 0, Span::zero(), now()), Decision::StartNow);
        assert_eq!(
            decide(None, 22, Span::zero(), now()),
            Decision::UnknownReset
        );
    }

    #[test]
    fn two_messages_are_at_least_the_minimum_gap_apart() {
        let first = Instant::now();
        assert!(message_allowed(None, first));
        assert!(!message_allowed(Some(first), first));
        assert!(!message_allowed(
            Some(first),
            first + MIN_MESSAGE_GAP - Duration::from_secs(1)
        ));
        assert!(message_allowed(Some(first), first + MIN_MESSAGE_GAP));
    }
}
