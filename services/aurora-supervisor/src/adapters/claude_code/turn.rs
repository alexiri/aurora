//! What ends a turn (`docs/12 §Adapter claude-code`, "A turn and its subagents").
//!
//! The pinned CLI ends every *run* with a `result`: the run of the person's message, and one run
//! for each subagent (a background `local_agent` task) that finished while no run could take its
//! notification. A turn is the run of its own message **and** those of its subagents, so
//! [`TurnState`] follows, from the lines as [`Signal`]s:
//! - the echo of the turn's own message (`--replay-user-messages`, matched by the line's `uuid`):
//!   what the child wrote before it belongs to an earlier run and is held back;
//! - the subagents started, ended and reported (by a run's `result`, or by the CLI replaying the
//!   notification into a run that was still open);
//! - each run's `result`: one with a `task-notification` origin and no echo before it is not the
//!   turn's and ends nothing.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use crate::detail::DetailPart;
use crate::harness::HarnessEvent;

/// The bounds of what is held back before the echo. A real run echoes first, so the hold is only
/// ever an earlier run's short tail; past a bound, further events are dropped.
const HELD_EVENTS: usize = 512;
const HELD_BYTES: usize = 1 << 20;

/// What a line says about the turn's end.
#[derive(Debug, Clone, PartialEq)]
pub enum Signal {
    /// `system/init`: a run begins.
    RunStarted,
    /// A replayed user line: its `uuid`.
    Replayed { uuid: String },
    /// A replayed line the CLI wrote itself (typed `origin`), handing a task's notification to the
    /// run that is open: that task gets no run of its own.
    Taken { run_id: String },
    TaskStarted {
        run_id: String,
        task_id: String,
        backgrounded: bool,
    },
    TaskChanged {
        task_id: String,
        backgrounded: Option<bool>,
        ended: bool,
    },
    /// The ids of the tasks that run in the background now.
    TasksRunning(HashSet<String>),
    Result {
        /// The `runId` of the task the run was about; `None` for the run of a message.
        about: Option<String>,
        /// This run's own share of the usage.
        usage: Option<Value>,
    },
}

/// The statuses of `task_notification` and `task_updated` that end a task.
pub const TASK_ENDED: [&str; 4] = ["completed", "failed", "killed", "stopped"];

/// The `runId` of a line whose typed origin says it is about a task.
pub fn about_task(v: &Value) -> Option<String> {
    let origin = v.get("origin")?;
    (origin.get("kind").and_then(Value::as_str) == Some("task-notification")).then(|| {
        origin
            .get("runId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    })
}

/// The signal of a `system` line (other than `init`) or a `user` line.
pub fn signal(v: &Value) -> Option<Signal> {
    let text = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    let ended = |s: Option<&str>| s.is_some_and(|s| TASK_ENDED.contains(&s));
    if v.get("type").and_then(Value::as_str) == Some("user") {
        if v.get("isReplay").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        return match v.get("origin") {
            Some(_) => about_task(v).map(|run_id| Signal::Taken { run_id }),
            None => text("uuid").map(|u| Signal::Replayed { uuid: u.to_owned() }),
        };
    }
    match text("subtype")? {
        // Only subagents hold a turn open: a background command outlives it.
        "task_started" if text("task_type") == Some("local_agent") => Some(Signal::TaskStarted {
            run_id: text("run_id")?.to_owned(),
            task_id: text("task_id")?.to_owned(),
            backgrounded: v.get("is_backgrounded").and_then(Value::as_bool) == Some(true),
        }),
        "task_notification" => Some(Signal::TaskChanged {
            task_id: text("task_id")?.to_owned(),
            backgrounded: None,
            ended: ended(text("status")),
        }),
        "task_updated" => Some(Signal::TaskChanged {
            task_id: text("task_id")?.to_owned(),
            backgrounded: v.pointer("/patch/is_backgrounded").and_then(Value::as_bool),
            ended: ended(v.pointer("/patch/status").and_then(Value::as_str)),
        }),
        "background_tasks_changed" => Some(Signal::TasksRunning(
            v.get("tasks")?
                .as_array()?
                .iter()
                .filter_map(|t| t.get("task_id").and_then(Value::as_str))
                .map(str::to_owned)
                .collect(),
        )),
        _ => None,
    }
}

#[derive(Debug)]
struct Agent {
    task_id: String,
    running: bool,
    backgrounded: bool,
}

#[derive(Debug, Default)]
pub struct TurnState {
    /// The `uuid` written on the turn's own message.
    own: String,
    echoed: bool,
    /// The turn's own message has had its `result`.
    answered: bool,
    /// A run is open (it has started and has no `result` yet).
    run_open: bool,
    /// Keyed by the task's `run_id`; an entry goes once the model has been told of its end.
    agents: BTreeMap<String, Agent>,
    /// The turn was held for a subagent.
    was_held: bool,
    held: Vec<HarnessEvent>,
    held_bytes: usize,
    usage: Option<Value>,
}

/// What a line leaves to do.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    pub events: Vec<HarnessEvent>,
    /// The turn's one terminal event.
    pub end: Option<HarnessEvent>,
}

impl TurnState {
    pub fn new(own: String) -> Self {
        Self {
            own,
            ..Self::default()
        }
    }

    /// One line: its events, its signal, and its `result` as the mapper classified it.
    /// `steer_waiting`: a steer is written to the child and not echoed yet.
    pub fn apply(
        &mut self,
        events: Vec<HarnessEvent>,
        signal: Option<Signal>,
        terminal: Option<HarnessEvent>,
        steer_waiting: bool,
    ) -> Step {
        let mut step = Step::default();
        let mut failed = None;
        match signal {
            Some(Signal::RunStarted) => self.run_open = true,
            Some(Signal::Replayed { uuid }) if uuid == self.own => {
                self.echoed = true;
                self.release(&mut step.events);
            }
            Some(Signal::Taken { run_id }) => self.told(&run_id),
            Some(Signal::TaskStarted {
                run_id,
                task_id,
                backgrounded,
            }) => {
                self.agents.insert(
                    run_id,
                    Agent {
                        task_id,
                        running: true,
                        backgrounded,
                    },
                );
            }
            Some(Signal::TaskChanged {
                task_id,
                backgrounded,
                ended,
            }) => {
                for a in self.agents.values_mut().filter(|a| a.task_id == task_id) {
                    a.backgrounded = backgrounded.unwrap_or(a.backgrounded);
                    a.running &= !ended;
                }
            }
            Some(Signal::TasksRunning(ids)) => {
                for a in self.agents.values_mut().filter(|a| a.backgrounded) {
                    a.running &= ids.contains(&a.task_id);
                }
            }
            Some(Signal::Result { about, usage }) => {
                self.add_usage(usage);
                self.run_open = false;
                let ours = about.is_none() || self.echoed;
                let of_agent = about.as_ref().is_some_and(|r| self.agents.contains_key(r));
                if let Some(run_id) = &about {
                    self.told(run_id);
                }
                if ours && !self.answered {
                    self.answered = true;
                    // A CLI that gave no echo: what was held is this run's.
                    self.release(&mut step.events);
                } else if !self.answered {
                    // An earlier run, not this turn's: nothing of it is shown.
                    self.held.clear();
                    self.held_bytes = 0;
                }
                // A failed run of the turn ends it at once. A later run about a task the turn
                // did not start is not the turn's to fail.
                if (ours && about.is_none() || of_agent || (ours && !self.was_held))
                    && matches!(terminal, Some(HarnessEvent::Error { .. }))
                {
                    failed = terminal;
                }
            }
            Some(Signal::Replayed { .. }) | None => {}
        }
        for e in events {
            let opens = matches!(
                e,
                HarnessEvent::TextDelta { .. }
                    | HarnessEvent::ThinkingDelta { .. }
                    | HarnessEvent::ToolStarted { .. }
                    | HarnessEvent::ToolFinished { .. }
            );
            self.run_open |= opens;
            // A detail is held with what it belongs to, but opens no run: a subagent's lines
            // are only details, and they change nothing about when the turn ends.
            if (opens || matches!(e, HarnessEvent::Detail(_))) && !self.echoed && !self.answered {
                self.hold(e);
                continue;
            }
            step.events.push(e);
        }
        step.end = failed.or_else(|| self.over(steer_waiting));
        step
    }

    /// `Done`, once the message is answered and no subagent is left to wait for.
    fn over(&mut self, steer_waiting: bool) -> Option<HarnessEvent> {
        if !self.answered {
            return None;
        }
        if self.agents.values().any(|a| a.backgrounded) {
            self.was_held = true;
            return None;
        }
        // A held turn also waits for the run of a steer it was handed between two runs.
        if self.was_held && (steer_waiting || self.run_open) {
            return None;
        }
        Some(self.done())
    }

    /// Whether only a silent child keeps the turn open: the message is answered, no subagent
    /// runs and no run is open, so what is still awaited (the run about an ended task) may never
    /// come.
    pub fn may_give_up(&self) -> bool {
        self.answered
            && !self.run_open
            && !self.agents.values().any(|a| a.backgrounded && a.running)
    }

    pub fn done(&mut self) -> HarnessEvent {
        HarnessEvent::Done {
            usage: self.usage.take(),
        }
    }

    /// The model was told of the task's end, by a run's `result` or a notification it took.
    fn told(&mut self, run_id: &str) {
        if self.agents.get(run_id).is_some_and(|a| !a.running) {
            self.agents.remove(run_id);
        }
    }

    fn hold(&mut self, e: HarnessEvent) {
        let size = match &e {
            HarnessEvent::TextDelta { delta, .. } | HarnessEvent::ThinkingDelta { delta } => {
                delta.len()
            }
            HarnessEvent::ToolStarted { summary, .. } => summary.len(),
            HarnessEvent::Detail(d) => d.body.len(),
            _ => 0,
        };
        // Details give way, newest first: they never cost the hold another event.
        if !matches!(e, HarnessEvent::Detail(_)) {
            while self.held.len() >= HELD_EVENTS || self.held_bytes + size > HELD_BYTES {
                let Some(i) = self
                    .held
                    .iter()
                    .rposition(|h| matches!(h, HarnessEvent::Detail(_)))
                else {
                    break;
                };
                if let HarnessEvent::Detail(d) = self.held.remove(i) {
                    self.held_bytes -= d.body.len();
                }
            }
        }
        // The end of a step that is held is always taken: a step is shown whole or not at all.
        let ends_a_held_step = matches!(&e, HarnessEvent::ToolFinished { call_id, .. }
            if self.held.iter().any(|h| matches!(h, HarnessEvent::ToolStarted { call_id: c, .. } if c == call_id)));
        if ends_a_held_step
            || (self.held.len() < HELD_EVENTS && self.held_bytes + size <= HELD_BYTES)
        {
            self.held_bytes += size;
            self.held.push(e);
        }
    }

    /// Passes on what was held. Text before the echo is an earlier run's and is not the answer;
    /// its tool calls are shown when this run goes on to answer the message, each whole: a step
    /// whose start was never read here is left out.
    fn release(&mut self, out: &mut Vec<HarnessEvent>) {
        let echoed = self.echoed;
        let mut started = HashSet::new();
        // The calls of the subagents whose lines are kept: a nested one's lines name these.
        let mut nested = HashSet::new();
        for e in std::mem::take(&mut self.held) {
            match &e {
                // Filed under its call, but it is that run's words; the call's input has them.
                HarnessEvent::Detail(d) if echoed && d.part == DetailPart::Prompt => continue,
                HarnessEvent::Detail(d) => match &d.parent_call_id {
                    Some(parent) => {
                        if !started.contains(parent) && !nested.contains(parent) {
                            continue;
                        }
                        nested.extend(d.call_id.clone());
                    }
                    None => {
                        let kept = match d.part {
                            DetailPart::ToolInput | DetailPart::ToolOutput => {
                                d.call_id.as_ref().is_some_and(|c| started.contains(c))
                            }
                            DetailPart::Text | DetailPart::Prompt | DetailPart::Thinking => !echoed,
                        };
                        if !kept {
                            continue;
                        }
                    }
                },
                HarnessEvent::TextDelta { .. } | HarnessEvent::ThinkingDelta { .. } if echoed => {
                    continue;
                }
                HarnessEvent::ToolStarted { call_id, .. } => {
                    started.insert(call_id.clone());
                }
                HarnessEvent::ToolFinished { call_id, .. } if !started.contains(call_id) => {
                    continue;
                }
                _ => {}
            }
            out.push(e);
        }
        self.held_bytes = 0;
    }

    /// Adds one run's share to the turn's.
    pub fn add_usage(&mut self, run: Option<Value>) {
        let Some(run) = run else { return };
        let Some(total) = &mut self.usage else {
            self.usage = Some(run);
            return;
        };
        add_counts(total, &run);
        let Some(models) = run.get("by_model").and_then(Value::as_array) else {
            return;
        };
        let Some(total) = total.as_object_mut() else {
            return;
        };
        let by_model = total.entry("by_model").or_insert_with(|| json!([]));
        let Some(by_model) = by_model.as_array_mut() else {
            return;
        };
        for m in models {
            match by_model.iter_mut().find(|t| t["model"] == m["model"]) {
                Some(t) => add_counts(t, m),
                None => by_model.push(m.clone()),
            }
        }
        by_model.sort_by(|a, b| a["model"].as_str().cmp(&b["model"].as_str()));
    }
}

fn add_counts(total: &mut Value, more: &Value) {
    for k in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ] {
        let n = |v: &Value| v.get(k).and_then(Value::as_i64).unwrap_or(0);
        let sum = n(total).saturating_add(n(more));
        total[k] = json!(sum);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detail;

    fn text(delta: &str) -> HarnessEvent {
        HarnessEvent::TextDelta {
            message_id: "m".into(),
            delta: delta.into(),
            reply_to: None,
        }
    }

    fn started(id: &str) -> HarnessEvent {
        HarnessEvent::ToolStarted {
            call_id: id.into(),
            name: "Bash".into(),
            summary: "x".into(),
            skill: None,
        }
    }

    fn finished(id: &str) -> HarnessEvent {
        HarnessEvent::ToolFinished {
            call_id: id.into(),
            ok: true,
            summary: None,
        }
    }

    fn echo(t: &mut TurnState) -> Vec<HarnessEvent> {
        let own = Signal::Replayed { uuid: "own".into() };
        t.apply(Vec::new(), Some(own), None, false).events
    }

    /// A detail follows what it belongs to: an earlier run's words are dropped, a call's input
    /// and output stay with its step, and a subagent's lines stay with the call that started it.
    #[test]
    fn claude_code_what_is_held_of_details_follows_its_step() {
        let input = |id: &str| detail::tool_input(id, "Bash", "x");
        let output = |id: &str| detail::tool_output(id, true, "y");
        let words = |parent: &str| detail::under(detail::text(parent, "s", "w"), parent);
        let inside = |parent: &str, e: HarnessEvent| detail::under(e, parent);
        let mut t = TurnState::new("own".into());
        let held = vec![
            detail::thinking(None, "earlier thought"),
            // The end of a step whose start was never read here.
            output("gone"),
            finished("gone"),
            words("gone"),
            inside("gone", input("g1")),
            words("g1"),
            started("a"),
            input("a"),
            detail::prompt("a", "earlier task"),
            words("a"),
            inside("a", input("b")),
            // A nested call: its own lines are two calls down from a kept step.
            words("b"),
            inside("a", output("b")),
            output("a"),
            finished("a"),
        ];
        assert!(t.apply(held, None, None, false).events.is_empty());
        assert_eq!(
            echo(&mut t),
            [
                started("a"),
                input("a"),
                words("a"),
                inside("a", input("b")),
                words("b"),
                inside("a", output("b")),
                output("a"),
                finished("a"),
            ]
        );
    }

    #[test]
    fn claude_code_details_give_way_and_push_nothing_else_out_of_the_hold() {
        let big = |n: usize| detail::thinking(None, &"x ".repeat(n / 2));
        // Count: a hold full of details still takes every step.
        let mut t = TurnState::new("own".into());
        for i in 0..HELD_EVENTS * 2 {
            let id = i.to_string();
            t.apply(
                vec![detail::tool_input(&id, "Bash", "x")],
                None,
                None,
                false,
            );
        }
        assert_eq!(t.held.len(), HELD_EVENTS);
        t.apply(vec![started("a"), text("t")], None, None, false);
        assert_eq!(t.held.len(), HELD_EVENTS);
        assert!(t.held.contains(&started("a")) && t.held.contains(&text("t")));
        // Bytes: details are counted, and go when a normal event needs the room.
        let mut t = TurnState::new("own".into());
        for _ in 0..64 {
            t.apply(vec![big(60 * 1024)], None, None, false);
        }
        assert!(t.held_bytes <= HELD_BYTES, "{}", t.held_bytes);
        assert!(t.held.len() < 64);
        let long = text(&"y".repeat(HELD_BYTES));
        t.apply(vec![long.clone()], None, None, false);
        assert_eq!(t.held, [long]);
    }

    #[test]
    fn claude_code_what_is_held_is_bounded_and_no_step_is_shown_by_halves() {
        let mut t = TurnState::new("own".into());
        // A step whose start another reader took.
        let step = t.apply(vec![finished("gone"), started("a")], None, None, false);
        assert!(step.events.is_empty());
        for _ in 0..HELD_EVENTS * 2 {
            t.apply(vec![started("more")], None, None, false);
        }
        t.apply(vec![finished("a")], None, None, false);
        assert_eq!(t.held.len(), HELD_EVENTS + 1);
        let out = echo(&mut t);
        assert!(!out.contains(&finished("gone")));
        assert!(out.contains(&started("a")) && out.contains(&finished("a")));

        let mut t = TurnState::new("own".into());
        t.apply(vec![text(&"x".repeat(HELD_BYTES + 1))], None, None, false);
        assert!(t.held.is_empty());
        // Another line's uuid is not the echo.
        let other = Signal::Replayed {
            uuid: "steer".into(),
        };
        t.apply(Vec::new(), Some(other), None, false);
        assert!(!t.echoed);
    }
}
