use mcp_config::Scheduler as Settings;
use mcp_logging::Metrics;
use mcp_registry::{Hold, ResourceClaim, TaskContext, ToolError};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ToolError>;
const RETENTION: Duration = Duration::from_secs(600);
const CLEANUP: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Ready,
    Running,
    Draining,
    Completed,
    Cancelled,
    Expired,
    Failed,
}
impl State {
    fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Cancelled | Self::Expired | Self::Failed
        )
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub task_id: String,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    pub manual_review: bool,
}

struct Task {
    owner: Uuid,
    ctx: TaskContext,
    state: State,
    since: Instant,
    started: Option<Instant>,
    call_timeout: Duration,
    reason: Option<ToolError>,
    locks: Vec<ResourceClaim>,
}
impl Task {
    fn transition(&mut self, state: State, now: Instant) {
        self.state = state;
        self.since = now;
        if state == State::Ready {
            self.started.get_or_insert(now);
        }
        if state.terminal() {
            self.ctx.release();
            self.locks.clear();
        }
    }
    fn stop(&mut self, error: ToolError, now: Instant) {
        if self.state.terminal() || self.state == State::Draining {
            return;
        }
        self.reason = Some(error);
        self.ctx.cancel();
        self.transition(
            if self.state == State::Running {
                State::Draining
            } else {
                self.end_state()
            },
            now,
        );
    }
    fn end_state(&self) -> State {
        match self.reason {
            Some(ToolError::Timeout) => State::Expired,
            Some(ToolError::Cancelled) => State::Cancelled,
            Some(_) => State::Failed,
            None => State::Completed,
        }
    }
}

pub struct Scheduler {
    tasks: HashMap<Uuid, Task>,
    queue: VecDeque<Uuid>,
    slot: Option<Uuid>,
    capacity: usize,
    queue_timeout: Duration,
    idle: Duration,
    total: Duration,
    timeouts: u64,
    manual: bool,
}

impl Scheduler {
    pub fn new(cfg: &Settings) -> Self {
        Self {
            tasks: HashMap::new(),
            queue: VecDeque::new(),
            slot: None,
            capacity: cfg.queue_capacity,
            queue_timeout: Duration::from_secs(cfg.queue_timeout_secs),
            idle: Duration::from_secs(cfg.idle_timeout_secs),
            total: Duration::from_secs(cfg.task_timeout_secs),
            timeouts: 0,
            manual: false,
        }
    }

    /// All deadline evaluation and promotion happens under the same router lock.
    pub fn tick(&mut self, now: Instant) {
        self.tasks.retain(|_, task| {
            let elapsed = now.saturating_duration_since(task.since);
            let expired = match task.state {
                State::Queued => elapsed >= self.queue_timeout,
                State::Running | State::Ready => {
                    let limit = if task.state == State::Running {
                        task.call_timeout
                    } else {
                        self.idle
                    };
                    elapsed >= limit
                        || now.saturating_duration_since(task.started.unwrap()) >= self.total
                }
                State::Draining => {
                    self.manual |= elapsed >= CLEANUP;
                    false
                }
                _ => return elapsed < RETENTION,
            };
            if expired {
                task.stop(ToolError::Timeout, now);
                self.timeouts += 1;
            }
            true
        });
        self.promote(now);
    }

    fn promote(&mut self, now: Instant) {
        self.queue
            .retain(|id| self.tasks.get(id).is_some_and(|t| t.state == State::Queued));
        if self
            .slot
            .is_some_and(|id| self.tasks.get(&id).is_none_or(|t| t.state.terminal()))
        {
            self.slot = None;
        }
        if !self.manual
            && self.slot.is_none()
            && let Some(id) = self.queue.pop_front()
        {
            self.tasks
                .get_mut(&id)
                .unwrap()
                .transition(State::Ready, now);
            self.slot = Some(id);
        }
    }

    pub fn create(&mut self, owner: Uuid, now: Instant) -> Result<Snapshot> {
        self.tick(now);
        if self.manual {
            return Err(ToolError::UnknownOutcome);
        }
        if self.slot.is_some() && self.queue.len() >= self.capacity {
            return Err(ToolError::QueueFull);
        }
        let id = Uuid::new_v4();
        self.tasks.insert(
            id,
            Task {
                owner,
                ctx: TaskContext::new(id),
                state: State::Queued,
                since: now,
                started: None,
                call_timeout: Duration::ZERO,
                reason: None,
                locks: Vec::new(),
            },
        );
        self.queue.push_back(id);
        self.promote(now);
        self.status(owner, id)
    }

    fn owned(&mut self, owner: Uuid, id: Uuid) -> Result<&mut Task> {
        self.tasks
            .get_mut(&id)
            .filter(|t| t.owner == owner)
            .ok_or(ToolError::InvalidArguments)
    }
    pub fn status(&self, owner: Uuid, id: Uuid) -> Result<Snapshot> {
        let t = self
            .tasks
            .get(&id)
            .filter(|t| t.owner == owner)
            .ok_or(ToolError::InvalidArguments)?;
        Ok(Snapshot {
            task_id: id.to_string(),
            state: t.state,
            queue_position: self.queue.iter().position(|q| q == &id).map(|i| i + 1),
            reason: t.reason.map(ToolError::code),
            manual_review: self.manual,
        })
    }

    pub fn finish(&mut self, owner: Uuid, id: Uuid, now: Instant) -> Result<Snapshot> {
        self.tick(now);
        let t = self.owned(owner, id)?;
        match t.state {
            State::Ready => {
                t.transition(State::Draining, now);
                t.transition(State::Completed, now);
            }
            State::Running | State::Draining => return Err(ToolError::TaskBusy),
            State::Queued => return Err(ToolError::TaskNotReady),
            _ => {}
        }
        self.promote(now);
        self.status(owner, id)
    }

    pub fn cancel(&mut self, owner: Uuid, id: Uuid, now: Instant) -> Result<Snapshot> {
        self.tick(now);
        self.owned(owner, id)?.stop(ToolError::Cancelled, now);
        self.promote(now);
        self.status(owner, id)
    }
    pub fn disconnect(&mut self, owner: Uuid, now: Instant) {
        for t in self.tasks.values_mut().filter(|t| t.owner == owner) {
            t.stop(ToolError::Cancelled, now);
        }
        self.tick(now);
    }

    pub fn ready(&mut self, owner: Uuid, id: Uuid) -> Result<()> {
        match self.owned(owner, id)?.state {
            State::Ready => Ok(()),
            State::Running => Err(ToolError::TaskBusy),
            _ => Err(ToolError::TaskNotReady),
        }
    }
    pub fn begin(
        &mut self,
        owner: Uuid,
        id: Uuid,
        claim: ResourceClaim,
        timeout: Duration,
        now: Instant,
    ) -> Result<TaskContext> {
        self.tick(now);
        self.ready(owner, id)?;
        let t = self.owned(owner, id)?;
        if let Some(held) = t.locks.iter().find(|l| l.key == claim.key) {
            if *held != claim {
                return Err(ToolError::ResourceBusy);
            }
        } else {
            t.locks.push(claim);
        }
        t.call_timeout = timeout;
        t.transition(State::Running, now);
        Ok(t.ctx.clone())
    }

    /// Called only by the worker after the native operation has stopped.
    pub fn returned(&mut self, id: Uuid, fatal: Option<ToolError>, now: Instant) -> Result<()> {
        self.tick(now);
        let t = self.tasks.get_mut(&id).ok_or(ToolError::InvalidArguments)?;
        if !matches!(t.state, State::Draining | State::Running) {
            return Err(ToolError::TaskNotReady);
        }
        if let Some(error) = fatal {
            t.stop(error, now);
        }
        t.locks.retain(|l| l.hold == Hold::Task);
        let reason = t.reason;
        t.transition(
            if reason.is_none() {
                State::Ready
            } else {
                t.end_state()
            },
            now,
        );
        if fatal == Some(ToolError::UnknownOutcome) {
            self.manual = true;
        }
        self.promote(now);
        reason.map_or(Ok(()), Err)
    }
    pub fn metrics(&self) -> Metrics {
        let active = self.slot.and_then(|id| self.tasks.get(&id));
        Metrics {
            queue_depth: self.queue.len(),
            running_tasks: usize::from(
                active.is_some_and(|t| matches!(t.state, State::Running | State::Draining)),
            ),
            timeouts: self.timeouts,
            resources: active.map_or(0, |t| t.locks.len()),
        }
    }
    pub fn manual_review(&self) -> bool {
        self.manual
    }
    pub fn states(&self) -> impl Iterator<Item = (Uuid, State)> + '_ {
        self.tasks.iter().map(|(id, t)| (*id, t.state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_registry::ValidatedArgs;
    fn scheduler() -> Scheduler {
        Scheduler::new(&Settings {
            max_concurrent_tasks: 1,
            queue_capacity: 1,
            queue_timeout_secs: 10,
            idle_timeout_secs: 20,
            task_timeout_secs: 30,
        })
    }
    fn id(s: Snapshot) -> Uuid {
        s.task_id.parse().unwrap()
    }
    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn fifo_reuse_ownership_and_idempotent_finish() {
        let (mut s, owner, now) = (scheduler(), Uuid::new_v4(), Instant::now());
        let a = id(s.create(owner, now).unwrap());
        let claim = ValidatedArgs::Screen.claim();
        s.begin(owner, a, claim, secs(1), now).unwrap();
        assert_eq!(s.finish(owner, a, now), Err(ToolError::TaskBusy));
        assert_eq!(s.ready(owner, a), Err(ToolError::TaskBusy));
        s.returned(a, None, now).unwrap();
        let b = id(s.create(owner, now).unwrap());
        assert_eq!(s.status(owner, b).unwrap().queue_position, Some(1));
        assert_eq!(s.create(owner, now), Err(ToolError::QueueFull));
        assert_eq!(s.ready(owner, b), Err(ToolError::TaskNotReady));
        assert!(s.ready(Uuid::new_v4(), a).is_err());
        s.begin(owner, a, claim, secs(1), now).unwrap();
        s.returned(a, None, now).unwrap();
        assert_eq!(s.metrics().resources, 1);
        let first = s.finish(owner, a, now).unwrap();
        assert_eq!(s.finish(owner, a, now).unwrap(), first);
        assert_eq!(s.metrics().resources, 0);
        s.ready(owner, b).unwrap();
        s.tick(now + RETENTION);
        assert!(s.status(owner, a).is_err());
    }

    #[test]
    fn cancellation_waits_for_worker_and_late_cleanup_quarantines() {
        let (mut s, owner, now) = (scheduler(), Uuid::new_v4(), Instant::now());
        let a = id(s.create(owner, now).unwrap());
        let ctx = s
            .begin(owner, a, ValidatedArgs::Screen.claim(), secs(10), now)
            .unwrap();
        assert_eq!(s.cancel(owner, a, now).unwrap().state, State::Draining);
        assert!(ctx.cancelled());
        assert_eq!(s.metrics().resources, 1);
        s.cancel(owner, a, now + secs(45)).unwrap();
        s.tick(now + CLEANUP);
        assert!(s.manual_review());
        assert_eq!(
            s.returned(a, None, now + CLEANUP),
            Err(ToolError::Cancelled)
        );
        assert_eq!(s.metrics().resources, 0);
        assert_eq!(
            s.create(owner, now + CLEANUP),
            Err(ToolError::UnknownOutcome)
        );
    }

    #[test]
    fn deadlines_and_disconnect_release_once() {
        let (mut s, owner, now) = (scheduler(), Uuid::new_v4(), Instant::now());
        let a = id(s.create(owner, now).unwrap());
        let b = id(s.create(owner, now).unwrap());
        s.tick(now + secs(10));
        assert_eq!(s.status(owner, b).unwrap().state, State::Expired);
        s.tick(now + secs(20));
        assert_eq!(s.status(owner, a).unwrap().state, State::Expired);
        let t = now + secs(25);
        let c = id(s.create(owner, t).unwrap());
        s.begin(owner, c, ValidatedArgs::Screen.claim(), secs(2), t)
            .unwrap();
        s.tick(t + secs(2));
        assert_eq!(s.status(owner, c).unwrap().state, State::Draining);
        assert_eq!(s.returned(c, None, t + secs(2)), Err(ToolError::Timeout));
        assert_eq!(s.metrics().timeouts, 3);
        s.create(owner, t + secs(3)).unwrap();
        s.create(owner, t + secs(3)).unwrap();
        s.disconnect(owner, t + secs(4));
        assert!(s.slot.is_none() && s.queue.is_empty());
    }
}
