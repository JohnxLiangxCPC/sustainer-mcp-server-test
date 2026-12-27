use mcp_config::Scheduler as Settings;
use mcp_logging::Metrics;
use mcp_registry::{Hold, ResourceClaim, TaskContext, ToolError};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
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
    pub(crate) fn terminal(self) -> bool {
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
    /// A new generation invalidates session, upload and observation IDs.
    #[serde(skip_serializing_if = "is_zero")]
    pub requeues: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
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
    // Record only denied requests for persistent locks. No call waits here.
    blocked_by: Vec<Uuid>,
    requeues: u64,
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
            self.blocked_by.clear();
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

// Retention needs only the immutable result, never a context or lock storage.
struct Outcome {
    owner: Uuid,
    state: State,
    reason: Option<ToolError>,
    requeues: u64,
}

pub struct Scheduler {
    tasks: HashMap<Uuid, Task>,
    history: HashMap<Uuid, Outcome>,
    // Completions are appended under the scheduler lock in time order.
    ended: VecDeque<(Instant, Uuid)>,
    unreported: usize,
    queue: VecDeque<Uuid>,
    slots: Vec<Uuid>,
    limit: usize,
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
            history: HashMap::new(),
            ended: VecDeque::new(),
            unreported: 0,
            queue: VecDeque::new(),
            slots: Vec::new(),
            limit: cfg.max_concurrent_tasks,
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
        while let Some(&(ended, id)) = self.ended.front() {
            if now.saturating_duration_since(ended) < RETENTION {
                break;
            }
            self.history.remove(&id);
            self.ended.pop_front();
        }
        self.unreported = self.unreported.min(self.ended.len());
        for task in self.tasks.values_mut() {
            let elapsed = now.saturating_duration_since(task.since);
            let expired = match task.state {
                State::Queued => {
                    elapsed >= self.queue_timeout
                        || task
                            .started
                            .is_some_and(|start| now.saturating_duration_since(start) >= self.total)
                }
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
                _ => continue,
            };
            if expired {
                task.stop(ToolError::Timeout, now);
                self.timeouts += 1;
            }
        }
        self.promote(now);
    }

    fn promote(&mut self, now: Instant) {
        for (id, t) in self.tasks.extract_if(|_, t| t.state.terminal()) {
            self.history.insert(
                id,
                Outcome {
                    owner: t.owner,
                    state: t.state,
                    reason: t.reason,
                    requeues: t.requeues,
                },
            );
            self.ended.push_back((t.since, id));
            self.unreported += 1;
        }
        self.queue.retain(|id| self.tasks.contains_key(id));
        self.slots.retain(|id| self.tasks.contains_key(id));
        while !self.manual && self.slots.len() < self.limit {
            let Some(id) = self.queue.pop_front() else {
                break;
            };
            self.tasks
                .get_mut(&id)
                .unwrap()
                .transition(State::Ready, now);
            self.slots.push(id);
        }
    }

    pub fn create(&mut self, owner: Uuid, now: Instant) -> Result<Snapshot> {
        self.tick(now);
        if self.manual {
            return Err(ToolError::UnknownOutcome);
        }
        if self.slots.len() >= self.limit && self.queue.len() >= self.capacity {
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
                blocked_by: vec![],
                requeues: 0,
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
    pub(crate) fn check_owner(&self, owner: Uuid, id: Uuid) -> Result<()> {
        let actual = self
            .tasks
            .get(&id)
            .map(|t| t.owner)
            .or_else(|| self.history.get(&id).map(|t| t.owner));
        if actual == Some(owner) {
            Ok(())
        } else {
            Err(ToolError::InvalidArguments)
        }
    }

    pub fn status(&self, owner: Uuid, id: Uuid) -> Result<Snapshot> {
        let (actual, state, reason, requeues) = if let Some(t) = self.tasks.get(&id) {
            (t.owner, t.state, t.reason, t.requeues)
        } else {
            let t = self.history.get(&id).ok_or(ToolError::InvalidArguments)?;
            (t.owner, t.state, t.reason, t.requeues)
        };
        if actual != owner {
            return Err(ToolError::InvalidArguments);
        }
        Ok(Snapshot {
            task_id: id.to_string(),
            state,
            queue_position: if state == State::Queued {
                self.queue.iter().position(|q| q == &id).map(|i| i + 1)
            } else {
                None
            },
            reason: reason.map(ToolError::code),
            manual_review: self.manual,
            requeues,
        })
    }

    pub fn finish(&mut self, owner: Uuid, id: Uuid, now: Instant) -> Result<Snapshot> {
        self.tick(now);
        if self.history.contains_key(&id) {
            return self.status(owner, id);
        }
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
        if self.history.contains_key(&id) {
            return self.status(owner, id);
        }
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
        self.check_owner(owner, id)?;
        if self.manual {
            return Err(ToolError::UnknownOutcome);
        }
        match self.tasks.get(&id).map(|t| t.state) {
            Some(State::Ready) => Ok(()),
            Some(State::Running) => Err(ToolError::TaskBusy),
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
        let instance = self.instance(owner, id)?;
        self.acquire(owner, id, instance, &[claim], timeout, now)
    }

    pub(crate) fn instance(&mut self, owner: Uuid, id: Uuid) -> Result<Uuid> {
        self.ready(owner, id)?;
        Ok(self.tasks[&id].ctx.instance())
    }

    /// Check the entire set before retaining anything. The caller owns the
    /// scheduler mutex across both phases, including task generation validation.
    pub(crate) fn acquire(
        &mut self,
        owner: Uuid,
        id: Uuid,
        instance: Uuid,
        claims: &[ResourceClaim],
        timeout: Duration,
        now: Instant,
    ) -> Result<TaskContext> {
        self.tick(now);
        if self.instance(owner, id)? != instance {
            return Err(ToolError::TaskNotReady);
        }
        let mut blockers = vec![];
        let mut denied = false;
        for &other in &self.slots {
            if other == id {
                continue;
            }
            for held in &self.tasks[&other].locks {
                if claims.iter().any(|claim| held.conflicts(*claim)) {
                    denied = true;
                    if held.hold == Hold::Task {
                        blockers.push(other);
                        break;
                    }
                }
            }
        }
        let t = self.tasks.get_mut(&id).unwrap();
        t.blocked_by = blockers;
        if denied {
            if !t.blocked_by.is_empty()
                && let Some(victim) = self.cycle_victim(id)
            {
                self.requeue(victim, now);
            }
            return Err(ToolError::ResourceBusy);
        }
        for &claim in claims {
            if !t.locks.iter().any(|held| {
                held.key == claim.key
                    && (held.mode == claim.mode || held.mode == mcp_registry::Mode::Exclusive)
                    && (held.hold == claim.hold || held.hold == Hold::Task)
            }) {
                t.locks.push(claim);
            }
        }
        t.call_timeout = timeout;
        t.transition(State::Running, now);
        Ok(t.ctx.clone())
    }

    // Only ready tasks can be part of a cycle. A running or draining worker
    // retains its claims until it actually returns, regardless of contention.
    fn cycle_victim(&self, start: Uuid) -> Option<Uuid> {
        let mut reachable = HashSet::new();
        let mut pending = vec![start];
        let mut reverse: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        while let Some(id) = pending.pop() {
            if !reachable.insert(id) {
                continue;
            }
            let Some(t) = self.tasks.get(&id).filter(|t| t.state == State::Ready) else {
                continue;
            };
            for &other in &t.blocked_by {
                reverse.entry(other).or_default().push(id);
                pending.push(other);
            }
        }
        // Traverse back to identify members of the cycle containing start.
        let mut cycle = HashSet::new();
        pending.push(start);
        while let Some(id) = pending.pop() {
            if cycle.insert(id)
                && let Some(parents) = reverse.get(&id)
            {
                pending.extend(parents.iter().copied());
            }
        }
        if cycle.len() < 2 {
            return None;
        }
        self.slots
            .iter()
            .rev()
            .find(|id| cycle.contains(id))
            .copied()
    }

    fn requeue(&mut self, id: Uuid, now: Instant) {
        let task = self.tasks.get_mut(&id).unwrap();
        debug_assert_eq!(task.state, State::Ready);
        task.ctx.release();
        task.locks.clear();
        task.blocked_by.clear();
        task.ctx = TaskContext::new(id);
        task.requeues += 1;
        // Keep the original total deadline and owner. Only queue time restarts.
        task.transition(State::Queued, now);
        self.slots.retain(|&other| other != id);
        for other in &self.slots {
            self.tasks
                .get_mut(other)
                .unwrap()
                .blocked_by
                .retain(|&key| key != id);
        }
        self.queue.push_back(id);
        self.promote(now);
    }

    /// Called only by the worker after the native operation has stopped.
    pub fn returned(&mut self, id: Uuid, fatal: Option<ToolError>, now: Instant) -> Result<()> {
        self.tick(now);
        if self.history.contains_key(&id) {
            return Err(ToolError::TaskNotReady);
        }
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
        let active = self.slots.iter().map(|id| &self.tasks[id]);
        Metrics {
            queue_depth: self.queue.len(),
            running_tasks: active
                .clone()
                .filter(|t| matches!(t.state, State::Running | State::Draining))
                .count(),
            timeouts: self.timeouts,
            resources: active.map(|t| t.locks.len()).sum(),
        }
    }
    pub fn manual_review(&self) -> bool {
        self.manual
    }
    pub fn states(&self) -> impl Iterator<Item = (Uuid, State)> + '_ {
        self.active_states()
            .chain(self.history.iter().map(|(id, t)| (*id, t.state)))
    }
    fn active_states(&self) -> impl Iterator<Item = (Uuid, State)> + '_ {
        self.tasks.iter().map(|(id, t)| (*id, t.state))
    }

    // Include only the new suffix of completed tasks. The router acknowledges
    // it under the same lock, after all state and metrics records succeed.
    pub(crate) fn observations(&self) -> impl Iterator<Item = (Uuid, State)> + '_ {
        let completed = self.ended.range(self.ended.len() - self.unreported..);
        self.active_states()
            .chain(completed.map(|&(_, id)| (id, self.history[&id].state)))
    }
    pub(crate) fn acknowledge(&mut self) {
        self.unreported = 0;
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

    use mcp_registry::{FileId, Mode, Resource};
    fn lock(key: Resource, mode: Mode, hold: Hold) -> ResourceClaim {
        ResourceClaim { key, mode, hold }
    }

    #[test]
    fn atomic_admission_read_sharing_and_no_partial_locks() {
        let (mut s, owner, now) = (scheduler(), Uuid::new_v4(), Instant::now());
        s.limit = 3;
        let [a, b, c] = std::array::from_fn(|_| id(s.create(owner, now).unwrap()));
        let read = lock(Resource::File(FileId(10, 9)), Mode::SharedRead, Hold::Call);
        let write = ResourceClaim {
            mode: Mode::Exclusive,
            ..read
        };
        let other = lock(Resource::Workspace, Mode::Exclusive, Hold::Task);
        s.begin(owner, a, read, secs(5), now).unwrap();
        s.begin(owner, b, read, secs(5), now).unwrap();
        let token = s.instance(owner, c).unwrap();
        assert!(matches!(
            s.acquire(owner, c, token, &[other, write], secs(5), now),
            Err(ToolError::ResourceBusy)
        ));
        assert_eq!(s.metrics().running_tasks, 2);
        assert_eq!(s.metrics().resources, 2);
        s.returned(b, None, now).unwrap();
        s.begin(owner, b, other, secs(5), now).unwrap();
        s.returned(b, None, now).unwrap();
        assert!(matches!(
            s.begin(owner, c, write, secs(5), now),
            Err(ToolError::ResourceBusy)
        ));
        s.returned(a, None, now).unwrap();
        s.begin(owner, c, write, secs(5), now).unwrap();
        s.returned(c, None, now).unwrap();
        assert_eq!(s.metrics().resources, 1);
    }

    #[test]
    fn newest_cycle_participant_requeues_behind_fifo_and_loses_old_state() {
        for reverse in [true, false] {
            let (mut s, owner, now) = (scheduler(), Uuid::new_v4(), Instant::now());
            s.limit = 2;
            let [a, b, c] = std::array::from_fn(|_| id(s.create(owner, now).unwrap()));
            let x = lock(Resource::Desktop, Mode::Exclusive, Hold::Task);
            let y = lock(Resource::Workspace, Mode::Exclusive, Hold::Task);
            s.begin(owner, a, x, secs(5), now).unwrap();
            s.returned(a, None, now).unwrap();
            let old = s.begin(owner, b, y, secs(5), now).unwrap();
            old.with_state(|value: &mut usize| {
                *value = 5;
                Ok(())
            })
            .unwrap();
            s.returned(b, None, now).unwrap();
            let mut requests = [(a, y), (b, x)];
            if reverse {
                requests.reverse()
            }
            for (id, claim) in requests {
                assert!(matches!(
                    s.begin(owner, id, claim, secs(5), now),
                    Err(ToolError::ResourceBusy)
                ));
            }
            assert!(old.cancelled());
            let status = s.status(owner, b).unwrap();
            assert_eq!((status.queue_position, status.requeues), (Some(1), 1));
            assert_eq!(s.status(owner, c).unwrap().state, State::Ready);
            assert_eq!(s.metrics().resources, 1);
            s.begin(owner, a, y, secs(5), now).unwrap();
            s.returned(a, None, now).unwrap();
            s.finish(owner, a, now).unwrap();
            assert!(matches!(
                s.acquire(owner, b, old.instance(), &[x], secs(5), now),
                Err(ToolError::TaskNotReady)
            ));
            let fresh = s.begin(owner, b, x, secs(5), now).unwrap();
            assert_eq!(fresh.with_state(|n: &mut usize| Ok(*n)).unwrap(), 0);
            assert_eq!(s.status(owner, b).unwrap().requeues, 1);
        }
    }

    #[test]
    fn disconnect_and_quarantine_preserve_other_slots_and_block_new_work() {
        let (mut s, owner, other, now) =
            (scheduler(), Uuid::new_v4(), Uuid::new_v4(), Instant::now());
        s.limit = 2;
        s.idle = secs(300);
        s.total = secs(300);
        let a = id(s.create(owner, now).unwrap());
        let b = id(s.create(other, now).unwrap());
        let x = ValidatedArgs::Screen.claim();
        let active = s.begin(owner, a, x, secs(120), now).unwrap();
        s.disconnect(owner, now);
        assert!(active.cancelled());
        assert!(matches!(
            s.begin(other, b, x, secs(5), now),
            Err(ToolError::ResourceBusy)
        ));
        s.ready(other, b).unwrap();
        s.tick(now + CLEANUP);
        assert_eq!(s.ready(other, b), Err(ToolError::UnknownOutcome));
        assert_eq!(
            s.cancel(other, b, now + CLEANUP).unwrap().state,
            State::Cancelled
        );
        assert_eq!(s.metrics().running_tasks, 1);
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
    fn history_retains_only_results_and_expires_without_refresh() {
        let (mut s, owner, other, now) =
            (scheduler(), Uuid::new_v4(), Uuid::new_v4(), Instant::now());
        let a = id(s.create(owner, now).unwrap());
        let completed = s.finish(owner, a, now).unwrap();
        s.acknowledge();
        let mut last = a;
        for _ in 0..1024 {
            last = id(s.create(owner, now + secs(2)).unwrap());
            s.cancel(owner, last, now + secs(2)).unwrap();
        }
        assert!(s.tasks.is_empty());
        assert_eq!(s.states().count(), 1025);
        assert_eq!(s.observations().count(), 1024);
        assert_eq!(s.status(other, a), Err(ToolError::InvalidArguments));
        assert_eq!(
            s.finish(other, last, now + secs(3)),
            Err(ToolError::InvalidArguments)
        );
        assert_eq!(
            s.cancel(other, a, now + secs(3)),
            Err(ToolError::InvalidArguments)
        );
        assert_eq!(s.ready(owner, a), Err(ToolError::TaskNotReady));
        assert_eq!(s.cancel(owner, a, now + secs(599)).unwrap(), completed);
        s.tick(now + RETENTION);
        assert!(s.status(owner, a).is_err());
        let cancelled = s.finish(owner, last, now + RETENTION).unwrap();
        assert_eq!(cancelled.state, State::Cancelled);
        assert_eq!(cancelled.reason, Some(ToolError::Cancelled.code()));
        assert_eq!(s.observations().count(), 1024);
        s.tick(now + RETENTION + secs(2));
        assert_eq!(s.observations().count(), 0);
        assert!(s.ended.is_empty() && s.history.is_empty());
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
        assert!(s.slots.is_empty() && s.queue.is_empty());
    }
}
