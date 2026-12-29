//! Speaking text with the operating system's speech synthesis.
//!
//! The app does not bundle a speech engine. On macOS it uses `say`, the system
//! speech synthesizer used by the accessibility Speak Selection feature; on
//! Linux it uses `spd-say` from Speech Dispatcher, the desktop's accessibility
//! speech service. That way speech follows the user's configured system voice
//! and rate.
//!
//! One utterance is tracked at a time: starting another (or stopping) ends the
//! one in flight, and a small watcher reaps the finished child process so it
//! never lingers as a zombie.

use std::{
    io::{self, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// How often the watcher checks whether the speech child has exited.
const WATCH_INTERVAL: Duration = Duration::from_millis(25);

/// Operating systems with a built-in speech command we know how to call.
///
/// The variant for another OS is unused on a given build, but kept so the
/// command plans can be tested on any host.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    MacOs,
    Linux,
    Other,
}

/// How to invoke the platform's speech service for one utterance.
#[derive(Debug, PartialEq, Eq)]
struct SpeechPlan {
    program: &'static str,
    args: Vec<String>,
    /// Whether the text is written to the child's stdin instead of passed as
    /// an argument.
    text_on_stdin: bool,
}

fn current_platform() -> Platform {
    #[cfg(target_os = "macos")]
    {
        Platform::MacOs
    }
    #[cfg(target_os = "linux")]
    {
        Platform::Linux
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Platform::Other
    }
}

fn speech_plan(platform: Platform, text: &str) -> Option<SpeechPlan> {
    match platform {
        // `say` reads the message from stdin when no message arguments are
        // given, so leading dashes in the answer are never parsed as options.
        Platform::MacOs => Some(SpeechPlan {
            program: "say",
            args: Vec::new(),
            text_on_stdin: true,
        }),
        // `--wait` keeps the child alive for the utterance, so stopping can
        // tell whether speech is still running. `--` protects answers that
        // begin with a dash.
        Platform::Linux => Some(SpeechPlan {
            program: "spd-say",
            args: vec!["--wait".to_string(), "--".to_string(), text.to_string()],
            text_on_stdin: false,
        }),
        Platform::Other => None,
    }
}

/// The command that stops any speech-dispatcher utterance in progress.
fn stop_plan(platform: Platform) -> Option<(&'static str, &'static [&'static str])> {
    match platform {
        // macOS stops `say` by terminating its child process instead.
        Platform::Linux => Some(("spd-say", &["-S"])),
        Platform::MacOs | Platform::Other => None,
    }
}

/// A result from a speech command that is only known after it starts.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpeechEvent {
    /// The speech command exited unsuccessfully.
    Failed { utterance_id: u64, error: String },
}

/// Results from speech utterances, consumed by an async pump.
pub(crate) struct SpeechEvents {
    rx: UnboundedReceiver<SpeechEvent>,
}

impl SpeechEvents {
    /// Wait for the next result from a speech utterance.
    pub(crate) async fn next(&mut self) -> Option<SpeechEvent> {
        self.rx.recv().await
    }
}

/// The child process and reporting state shared with its watcher thread.
struct RunningSpeech {
    child: Option<Child>,
    /// Cleared when the utterance is deliberately stopped or superseded, so
    /// its exit is not reported as a failure.
    report_failure: bool,
}

/// One utterance the app is tracking, shared with its watcher thread.
struct ActiveSpeech {
    platform: Platform,
    utterance_id: u64,
    state: Arc<Mutex<RunningSpeech>>,
}

/// The one speech utterance the app is currently producing, if any.
pub(crate) struct Speech {
    active: Option<ActiveSpeech>,
    events: UnboundedSender<SpeechEvent>,
    next_id: u64,
}

impl Speech {
    /// Start a speaker with nothing playing and its event stream.
    pub(crate) fn start() -> (Self, SpeechEvents) {
        let (events, rx) = mpsc::unbounded_channel();
        (
            Self {
                active: None,
                events,
                next_id: 0,
            },
            SpeechEvents { rx },
        )
    }

    /// Whether `utterance_id` is still the utterance being tracked. Used to
    /// ignore late results from speech that was stopped or superseded.
    pub(crate) fn is_current(&self, utterance_id: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.utterance_id == utterance_id)
    }

    /// Start speaking `text`, stopping any previous utterance first.
    pub(crate) fn speak(&mut self, text: &str) -> io::Result<()> {
        let platform = current_platform();
        let Some(plan) = speech_plan(platform, text) else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "speech synthesis is not available on this platform",
            ));
        };
        self.speak_plan(platform, plan, text)
    }

    fn speak_plan(&mut self, platform: Platform, plan: SpeechPlan, text: &str) -> io::Result<()> {
        self.stop();
        self.next_id += 1;
        let utterance_id = self.next_id;
        let active = start_command(platform, plan, text, utterance_id, &self.events)?;
        self.active = Some(active);
        Ok(())
    }

    /// Stop the current utterance, if one is playing.
    pub(crate) fn stop(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        let mut guard = active.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.report_failure = false;
        if guard.child.is_some()
            && let Some((program, args)) = stop_plan(active.platform)
        {
            let _ = Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Some(mut child) = guard.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn a speech command and a watcher that reaps it and reports non-zero
/// exits back to the UI.
fn start_command(
    platform: Platform,
    plan: SpeechPlan,
    text: &str,
    utterance_id: u64,
    events: &UnboundedSender<SpeechEvent>,
) -> io::Result<ActiveSpeech> {
    let mut command = Command::new(plan.program);
    command
        .args(&plan.args)
        .stdin(if plan.text_on_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    let stdin_text = plan.text_on_stdin.then(|| text.to_string());
    let state = Arc::new(Mutex::new(RunningSpeech {
        child: Some(child),
        report_failure: true,
    }));
    let watcher_state = Arc::clone(&state);
    let watcher_events = events.clone();

    let spawned = thread::Builder::new()
        .name("genesis-speech".to_string())
        .spawn(move || {
            if let (Some(mut stdin), Some(text)) = (stdin, stdin_text) {
                let _ = stdin.write_all(text.as_bytes());
                let _ = stdin.flush();
            }
            loop {
                let finished = {
                    let mut guard = watcher_state.lock().unwrap_or_else(PoisonError::into_inner);
                    let report_failure = guard.report_failure;
                    let wait_result = match guard.child.as_mut() {
                        Some(child) => child.try_wait(),
                        None => return,
                    };
                    match wait_result {
                        Ok(Some(status)) => {
                            guard.child = None;
                            Some(
                                (report_failure && !status.success())
                                    .then(|| format!("speech command exited with {status}")),
                            )
                        }
                        Err(error) => {
                            guard.child = None;
                            Some(report_failure.then(|| error.to_string()))
                        }
                        Ok(None) => None,
                    }
                };
                if let Some(error) = finished {
                    if let Some(error) = error {
                        let _ = watcher_events.send(SpeechEvent::Failed {
                            utterance_id,
                            error,
                        });
                    }
                    return;
                }
                thread::sleep(WATCH_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        // The watcher never ran, so reap the command here instead of leaving
        // it orphaned or holding a zombie.
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut child) = guard.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err(error);
    }

    Ok(ActiveSpeech {
        platform,
        utterance_id,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::{Platform, Speech, SpeechEvent, SpeechPlan, speech_plan, stop_plan};
    use std::{thread, time::Duration};

    #[cfg(unix)]
    const FIRST_UTTERANCE_ID: u64 = 1;
    #[cfg(unix)]
    const FAILING_EXIT_CODE: u8 = 3;
    #[cfg(unix)]
    const LINGERING_SPEECH_DELAY: &str = "0.3";
    #[cfg(unix)]
    const SUPPRESSION_WAIT: Duration = Duration::from_millis(400);

    #[test]
    fn macos_speaks_with_say_over_stdin() {
        let plan = speech_plan(Platform::MacOs, "-an answer").unwrap();
        assert_eq!(plan.program, "say");
        assert!(plan.args.is_empty());
        assert!(plan.text_on_stdin);
    }

    #[test]
    fn linux_speaks_with_speech_dispatcher_and_waits() {
        let plan = speech_plan(Platform::Linux, "-an answer").unwrap();
        assert_eq!(plan.program, "spd-say");
        assert_eq!(plan.args, ["--wait", "--", "-an answer"]);
        assert!(!plan.text_on_stdin);
        assert_eq!(stop_plan(Platform::Linux), Some(("spd-say", &["-S"][..])));
    }

    #[test]
    fn unsupported_platforms_report_no_speech_plan() {
        assert!(speech_plan(Platform::Other, "hello").is_none());
        assert!(stop_plan(Platform::Other).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_speech_command_reports_its_exit() {
        let (mut speech, mut events) = Speech::start();
        let plan = SpeechPlan {
            program: "sh",
            args: vec!["-c".to_string(), format!("exit {FAILING_EXIT_CODE}")],
            text_on_stdin: false,
        };
        speech.speak_plan(Platform::Other, plan, "").unwrap();

        let event = events
            .rx
            .blocking_recv()
            .expect("the failed command should report an event");
        match event {
            SpeechEvent::Failed {
                utterance_id,
                error,
            } => {
                assert!(speech.is_current(utterance_id));
                assert!(
                    error.contains(&FAILING_EXIT_CODE.to_string()),
                    "error was: {error}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn stopping_an_utterance_suppresses_its_failure() {
        let (mut speech, mut events) = Speech::start();
        let plan = SpeechPlan {
            program: "sh",
            args: vec![
                "-c".to_string(),
                format!("sleep {LINGERING_SPEECH_DELAY}; exit {FAILING_EXIT_CODE}"),
            ],
            text_on_stdin: false,
        };
        speech.speak_plan(Platform::Other, plan, "").unwrap();
        speech.stop();

        thread::sleep(SUPPRESSION_WAIT);
        assert!(events.rx.try_recv().is_err());
        assert!(!speech.is_current(FIRST_UTTERANCE_ID));
    }
}
