//! The dispatcher: which waiting task a thread takes next, which thread ends, and why a task still waits.

use super::sources::{self, Begin};
use super::tasks::{self, Kind, Setup, Source, Status, Task};
use super::worktree::{self, Place, Worktree};
use super::{Outcome, finished, of, prompts};
use crate::LockExt;
use crate::agent::fallback;
use crate::analytics::errors::host_error;
use crate::hub::{BotStatus, Hub};
use crate::store::{BotConfig, THREAD_PREFIX, now_ms};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

/// What a bot's waiting tasks can count on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Capacity {
    /// New threads the bot may start now, under its ceiling.
    pub free: usize,
    /// The bot's threads at work, those waiting on the user included.
    pub running: usize,
    /// The bot's agent is near its usage limit and the bot slows down there (`slowNearLimit`): one thread at a time.
    pub near_limit: bool,
    /// The bot's own turn is over. A task the turn adds starts once it ends, since stopping that turn drops the task.
    pub chat_free: bool,
}

/// A thread bot, to a task that follows one of its tasks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ThreadState {
    /// Its actor doesn't run: it ended, or was deleted.
    Gone,
    /// A turn of its runs.
    Busy,
    Idle,
}

/// Why a task waits (`work[].wait`).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Wait {
    /// It starts when a thread is free, or it can't start yet (`dispatch::held`) and takes no place meanwhile.
    Next,
    /// So many tasks are ahead of it.
    Behind { ahead: usize },
    /// It follows a task that isn't finished.
    After,
    /// It would start now, but the agent is near its usage limit and the bot slows down there (`slowNearLimit`). Its
    /// row names the agent ([`guarded_agent`], `wait.agent`).
    Usage,
    /// Every agent of its thread's chain is out of usage: its turn goes out again at `at` (ms), when the first one's
    /// limit resets (`fallback::resend`).
    LimitReset { at: i64 },
    /// Another work thread holds the shared folder lease.
    Folder,
}

/// Why `cfg`'s work waits near the usage limit and what the user can do about it, for the bot to pass on.
pub(super) fn usage_guard_note(cfg: &BotConfig) -> String {
    format!(
        "over {}% of a plan window, so the bot runs one thread at a time. Tell the user that is why work waits: they \
         can start a task anyway from its row, or turn off Slow down near usage limit in your Settings to run up to \
         Threads at once.",
        cfg.slow_near_limit_percent
    )
}

/// What the dispatcher does with a waiting task now.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Standing {
    /// The thread of the task it follows takes it, in the same session.
    Join(String),
    /// A new thread starts for it.
    Start,
    Wait(Wait),
}

enum Follows<'a> {
    /// An ordinary task: it follows nothing, or what it followed is gone, failed or was stopped.
    Nothing,
    /// What it follows isn't finished, or that thread is on another task.
    Unfinished,
    /// What it follows belongs to another chat (its own chat against a group's, or one group's against another's): the
    /// thread it would go on in isn't this task's to take. A row from before the admission check, it waits, never
    /// starts on its own.
    Foreign,
    Thread(&'a str),
}

/// Where `task` stands against what it follows. `all`: the whole box, so a row naming a task of another pool (a legacy
/// one) is answered from that task, never as ordinary work.
fn follows<'a>(all: &'a [Task], task: &Task, thread: &impl Fn(&str) -> ThreadState) -> Follows<'a> {
    let Some(before) = task.after.as_deref().and_then(|id| all.iter().find(|i| i.id == id)) else {
        return Follows::Nothing;
    };
    // A task goes on in the thread of the one it follows, and that thread is a thread of its own chat. A successor of
    // another chat's task has no such thread: it waits for a person to settle it, rather than take a stranger's.
    if !before.chat.same_chat(&task.chat) {
        return Follows::Foreign;
    }
    match (before.status, before.thread.as_deref()) {
        (Status::Waiting | Status::Working | Status::NeedsYou, _) => Follows::Unfinished,
        (Status::Done, Some(id)) if tasks::of_thread(all, id).is_some() => Follows::Unfinished,
        (Status::Done, Some(id)) => match thread(id) {
            ThreadState::Idle => Follows::Thread(id),
            ThreadState::Busy => Follows::Unfinished,
            ThreadState::Gone => Follows::Nothing,
        },
        _ => Follows::Nothing,
    }
}

/// Where each waiting task of `tasks` stands, lowest `order` first. Tasks that follow a finished one go to its
/// thread first: that thread already runs. A `held` task can't start whatever is free, so it waits without taking a
/// place the tasks behind it could use.
pub(super) fn standings(
    tasks: &[Task],
    all: &[Task],
    capacity: &Capacity,
    thread: impl Fn(&str) -> ThreadState,
    held: impl Fn(&Task) -> bool,
) -> Vec<(String, Standing)> {
    let mut waiting: Vec<&Task> = tasks.iter().filter(|i| i.status == Status::Waiting).collect();
    waiting.sort_by_key(|i| i.order);
    let (mut free, mut running) = (capacity.free, capacity.running);
    let mut taken: Vec<&str> = Vec::new();
    // Tasks that would go on in their thread but find every seat taken: first in line for the next one.
    let mut ahead = 0;
    let mut found: Vec<Option<Standing>> = waiting
        .iter()
        .map(|task| {
            if held(task) {
                return Some(Standing::Wait(Wait::Next));
            }
            match follows(all, task, &thread) {
                Follows::Nothing => None,
                Follows::Thread(id) if !taken.contains(&id) => {
                    taken.push(id);
                    // Its thread is idle: going on there takes a seat as a new thread would.
                    if free == 0 && task.source.seated() {
                        return Some(in_line(&mut ahead));
                    }
                    free = free.saturating_sub(1);
                    running += 1;
                    Some(Standing::Join(id.to_owned()))
                }
                Follows::Thread(_) | Follows::Unfinished | Follows::Foreign => Some(Standing::Wait(Wait::After)),
            }
        })
        .collect();
    for (task, standing) in waiting.iter().zip(found.iter_mut()).filter(|(_, s)| s.is_none()) {
        // The user started it by hand: it starts now, past the bot's ceiling and its own turn. One added from a group
        // doesn't wait for the bot's own turn either: that chat isn't the one it reports to.
        let user = task.source.is_user();
        let chat_busy = !capacity.chat_free && task.chat.is_own();
        *standing = Some(if !user && (free == 0 || chat_busy) {
            in_line(&mut ahead)
        } else if capacity.near_limit && running > 0 && !task.past_limit {
            // Only one that would start now waits for usage: one that waits for a seat waits for that.
            Standing::Wait(Wait::Usage)
        } else {
            if !user {
                free -= 1;
            }
            running += 1;
            Standing::Start
        });
    }
    waiting.iter().zip(found).filter_map(|(task, standing)| Some((task.id.clone(), standing?))).collect()
}

/// A task that waits for a seat behind the `ahead` tasks before it in line, which it joins.
fn in_line(ahead: &mut usize) -> Standing {
    *ahead += 1;
    Standing::Wait(if *ahead == 1 { Wait::Next } else { Wait::Behind { ahead: *ahead - 1 } })
}

/// Whether waiting `task` can't start now: its source holds it, or the worktree it had is still being looked over.
pub(super) fn held(hub: &Hub, task: &Task) -> bool {
    sources::held(hub, task) || task.worktree.as_ref().is_some_and(|w| w.left == worktree::Left::Settling)
}

/// Whether a turn of `id` runs. `over`: the actor whose turn is ending as this is asked (its status still says it
/// works).
fn turn_runs(hub: &Hub, id: &str, over: Option<&str>) -> bool {
    over != Some(id) && matches!(hub.runtime(id).status, BotStatus::Working | BotStatus::NeedsYou)
}

/// A thread busy with its agent's background work is busy with its task, which waits on it (`Outcome::Waiting`); one
/// with no task ends with that work all the same.
pub(super) fn thread_state(hub: &Hub, thread: &str, over: Option<&str>) -> ThreadState {
    if !hub.has_actor(thread) {
        ThreadState::Gone
    } else if turn_runs(hub, thread, over) || !hub.runtime(thread).background.is_empty() {
        ThreadState::Busy
    } else {
        ThreadState::Idle
    }
}

/// What one pool of `cfg`'s waiting tasks can count on now. `tasks`: its box; `own`: its own chat's work or its group
/// chats'.
pub(super) fn capacity_in_pool(hub: &Hub, cfg: &BotConfig, tasks: &[Task], over: Option<&str>, own: bool) -> Capacity {
    let stopping = stopping_in_pool(hub, cfg, tasks, over, own);
    let running = tasks.iter().filter(|task| task.chat.is_own() == own && task.status.live()).count() + stopping;
    let free = seats_left(cfg, tasks, stopping, own);
    // A turn the last host process left cut off is resumed by the bot's actor: it runs, though nothing says so yet.
    // A card left open past the chat's turn runs nothing.
    let chat_free = over == Some(cfg.id.as_str())
        || !(hub.runtime(&cfg.id).turn_runs() || crate::agent::bot::resumable(&hub.store, &cfg.id));
    let near_limit =
        cfg.slow_near_limit && crate::usage::above(hub, &starts_on(hub, cfg), f64::from(cfg.slow_near_limit_percent));
    Capacity { free, running, near_limit, chat_free }
}

/// The agent a new thread of `cfg`'s starts on, whose usage limit the guard watches: the threads' own (with Thread
/// settings on), past a resting one its fallback.
fn starts_on(hub: &Hub, cfg: &BotConfig) -> BotConfig {
    fallback::starting(&hub.store, &fallback::threads(cfg), now_ms())
}

/// The backend whose usage limit holds `cfg`'s work back, as a row (`wait.agent`), the bot's box lines and
/// `usage_guard` name it.
pub(super) fn guarded_agent(hub: &Hub, cfg: &BotConfig) -> String {
    starts_on(hub, cfg).backend
}

/// How many more of `cfg`'s own threads may work at once now (`tasks`: its box), past those working or still stopping.
pub(super) fn free_seats(hub: &Hub, cfg: &BotConfig, tasks: &[Task]) -> usize {
    capacity_in_pool(hub, cfg, tasks, None, true).free
}

/// Threads with no remaining task still hold the seat of the pool they were started from.
fn stopping_in_pool(hub: &Hub, cfg: &BotConfig, tasks: &[Task], over: Option<&str>, own: bool) -> usize {
    of(&hub.store, &cfg.id)
        .iter()
        .filter(|thread| {
            thread.group_origin.is_some() != own
                && tasks::of_thread(tasks, &thread.id).is_none()
                && turn_runs(hub, &thread.id, over)
        })
        .count()
}

/// The remaining seats under this pool's ceiling. No ceiling (`maxThreads` null or 0) is unlimited.
fn seats_left(cfg: &BotConfig, tasks: &[Task], stopping: usize, own: bool) -> usize {
    cfg.max_threads.filter(|&most| most > 0).map_or(usize::MAX, |most| {
        usize::from(most)
            .saturating_sub(tasks::in_seats(tasks, if own { tasks::Pool::Own } else { tasks::Pool::Group }) + stopping)
    })
}

/// What the usage guard did (`usage_guard`'s `action`).
#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum GuardAction {
    /// A task first waits because the agent is near its usage limit.
    Held,
    /// The user started one anyway.
    StartedAnyway,
}

/// Counts `usage_guard`: what it did to one of `cfg`'s tasks, and on which agent, so a guard that holds work back
/// when the agent wasn't near its limit shows.
pub(super) fn usage_guard(hub: &Hub, cfg: &BotConfig, action: GuardAction) {
    let properties = json!({"action": action, "agent": guarded_agent(hub, cfg)});
    crate::analytics::capture(
        hub,
        crate::analytics::Event::UsageGuard,
        properties.as_object().cloned().unwrap_or_default(),
    );
}

/// What a pass decided, done once the box is saved.
#[derive(Default)]
struct Plan {
    /// A new thread and the task it starts on.
    start: Vec<(BotConfig, Task)>,
    /// A thread and the task it takes next.
    join: Vec<(String, Task)>,
    /// Threads with no task left to work on: their actor stops, their transcript stays.
    end: Vec<String>,
    /// Thread bots no task names any more.
    delete: Vec<String>,
    /// A task left the box as it was about to start, so the next may start: another pass.
    again: bool,
    /// Worktrees of tasks that are over, which nothing works in any more: each goes if it is untouched.
    settle: Vec<(String, Worktree)>,
    /// Worktrees their thread removed meanwhile ([`worktree::hand_on`]): their dev servers end.
    gone: Vec<Worktree>,
}

/// Looks over `bot`'s box: waiting tasks go to threads where they can, threads with nothing left end. Run whenever the
/// box or one of its threads changes.
pub fn dispatch(hub: &Arc<Hub>, bot: &str) {
    run(hub, bot, None);
}

/// Maximum chained `plan.again` re-dispatch passes in one synchronous burst.
const MAX_DISPATCH_DEPTH: u8 = 4;

/// [`dispatch`], from the end of `over`'s turn (the bot's own, or one of its threads').
pub(super) fn run(hub: &Arc<Hub>, bot: &str, over: Option<&str>) {
    run_depth(hub, bot, over, 0);
}

fn run_depth(hub: &Arc<Hub>, bot: &str, over: Option<&str>, depth: u8) {
    let Some(cfg) = hub.store.bot(bot).ok().flatten().filter(|r| !r.deleted).map(|r| r.config) else { return };
    let plan = match tasks::change(hub, bot, |tasks| plan(hub, &cfg, tasks, over)) {
        Ok(plan) => plan,
        Err(error) => {
            host_error!(hub, "couldn't look over a bot's work", bot, error = format!("{error:#}"));
            // The hourly look tries again.
            super::sweep::arm(hub, bot);
            return;
        }
    };
    for (thread, task) in plan.start {
        begin(hub, bot, &thread, &task, true);
    }
    for (thread, task) in plan.join {
        if let Ok(Some(row)) = hub.store.bot(&thread) {
            begin(hub, bot, &row.config, &task, false);
        } else {
            host_error!(hub, "a thread that took more work is gone", thread);
        }
    }
    for thread in plan.end {
        // Looked at again under the box's lock: a message the user wrote to its thread since reopened its task
        // (`thread::message`, which holds the lock from there to the actor).
        let _g = hub.work.boxes.locked();
        if !tasks::thread_works(&hub.store, bot, &thread) {
            hub.stop_actor(&thread);
        }
    }
    for thread in plan.delete {
        if let Err(error) = hub.delete_bot(&thread) {
            tracing::warn!(thread, error = format!("{error:#}"), "couldn't remove a thread");
        }
    }
    for gone in &plan.gone {
        worktree::end_servers_in(hub, gone);
    }
    for (task, left) in plan.settle {
        let bot = bot.to_owned();
        worktree::settle_then(hub, &bot.clone(), &task, left, Some(super::leftovers::When::TaskEnd), move |hub| {
            dispatch(hub, &bot);
        });
    }
    if plan.again {
        if depth + 1 < MAX_DISPATCH_DEPTH {
            return run_depth(hub, bot, over, depth + 1);
        }
        tracing::warn!(bot, depth = depth + 1, "dispatch reached max recursion depth; deferring to sweep");
    }
    hub.emit_bot(bot);
    // What follows the bot from outside its chat counts it working while its box holds work.
    hub.outside_changed(bot);
    super::sweep::arm(hub, bot);
}

/// A task that goes on in a thread works in the project of the work before it there (`before`'s setup), and runs as
/// the user set that thread up (its agent, login, model, approvals, and the Fast mode and compaction picked in its model
/// panel), unless it was given its own: work that follows it keeps them too, the thread keeps what is its own once the
/// task it started with leaves the box (`tasks::own_of`), and the task tried again in a thread of its own still runs its
/// mode on the agent it is for.
fn keep_setup(task: &mut Task, before: Option<&Setup>) {
    let Some(before) = before else { return };
    let setup = &mut task.setup;
    if setup.cwd.is_none() {
        setup.cwd.clone_from(&before.cwd);
    }
    if setup.backend.is_none() && setup.login_profile.is_none() && setup.model.is_none() && setup.approval.is_none() {
        setup.backend.clone_from(&before.backend);
        setup.login_profile.clone_from(&before.login_profile);
        setup.model.clone_from(&before.model);
        setup.approval.clone_from(&before.approval);
        setup.fast_mode = setup.fast_mode.or(before.fast_mode);
        setup.compaction = setup.compaction.or(before.compaction);
    }
}

fn plan(hub: &Hub, cfg: &BotConfig, tasks: &mut Vec<Task>, over: Option<&str>) -> Result<Plan> {
    let mut plan = Plan::default();
    // A run whose routine was paused or deleted while it waited, a request the last host process took with it.
    tasks.retain(|i| i.status != Status::Waiting || !sources::withdrawn(hub, i));
    let seated = [tasks::in_seats(tasks, tasks::Pool::Own), tasks::in_seats(tasks, tasks::Pool::Group)];
    let initial_recovery_epoch = hub.concurrency.recovery_epoch();
    let mut planned_folders: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
    let mut deferred_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut admitted_in_pass = 0usize;
    let mut admitted_p0_in_pass = 0usize;
    let mut deferred_by_governor = false;

    loop {
        let standings = {
            let all: &[Task] = tasks;
            let mut grouped = Vec::new();
            for own in [true, false] {
                let pool: Vec<Task> = all.iter().filter(|task| task.chat.is_own() == own).cloned().collect();
                let capacity = capacity_in_pool(hub, cfg, all, over, own);
                grouped.extend(standings(
                    &pool,
                    all,
                    &capacity,
                    |thread| thread_state(hub, thread, over),
                    |task| deferred_ids.contains(&task.id) || held(hub, task) || super::plan::held(all, task),
                ));
            }
            grouped.sort_by_key(|(id, _)| all.iter().find(|task| task.id == *id).map_or(i64::MAX, |task| task.order));
            grouped
        };
        let mut deferred_this_round = false;
        let mut has_seat_waiter = false;
        let mut seat_waiter_by_pool = [false; 2];
        for (id, standing) in standings {
            if standing == Standing::Wait(Wait::Usage)
                && let Some(task) = tasks.iter_mut().find(|i| i.id == id && !i.usage_held)
            {
                task.usage_held = true;
                usage_guard(hub, cfg, GuardAction::Held);
            }
            if matches!(standing, Standing::Wait(Wait::Next | Wait::Behind { .. })) && !deferred_ids.contains(&id) {
                has_seat_waiter = true;
                if let Some(task) = tasks.iter().find(|task| task.id == id) {
                    seat_waiter_by_pool[usize::from(!task.chat.is_own())] = true;
                }
            }
            if matches!(standing, Standing::Wait(_)) {
                continue;
            }
            let joining = matches!(standing, Standing::Join(_));
            let Some(waiting_task) = tasks.iter().find(|task| task.id == id) else { continue };
            let before_task =
                waiting_task.after.as_deref().and_then(|before| tasks.iter().find(|task| task.id == before));
            let others = if joining { Vec::new() } else { checkouts(hub, tasks, &id) };
            if planned_isolation(hub, cfg, waiting_task, before_task, &others, joining)
                .shared_folder_key()
                .is_some_and(|key| hub.concurrency.is_folder_leased(&key))
            {
                deferred_by_governor = true;
                if deferred_ids.insert(id) {
                    deferred_this_round = true;
                }
                continue;
            }
            // What it follows began its thread's session, which it goes on in.
            let before = tasks.iter().find(|i| i.id == id).and_then(|i| i.after.clone());
            let before = before.and_then(|id| tasks.iter().position(|i| i.id == id));
            let began = before.is_some_and(|at| tasks[at].began);
            // The checkouts the bot's other threads work in now: a new one in the same checkout may get a worktree.
            let Some(at) = tasks.iter().position(|i| i.id == id) else { continue };
            if held(hub, &tasks[at]) || super::plan::held(tasks, &tasks[at]) {
                plan.again = true;
                continue;
            }
            let is_join = matches!(standing, Standing::Join(_));
            let before_wt = before.and_then(|b| tasks[b].worktree.as_ref()).filter(|w| w.left == worktree::Left::InUse);
            let before_folder = before.map(|b| tasks[b].folder(cfg));
            let priority = task_priority(&tasks[at]);
            let isolation =
                task_isolation_for_plan(hub, cfg, &tasks[at], before_wt, before_folder.as_deref(), &others, is_join);
            let folder_key = isolation.shared_folder_key();
            let extra_for_pass = if priority == crate::concurrency::Priority::P0Foreground && admitted_p0_in_pass == 0 {
                0
            } else {
                admitted_in_pass
            };
            if folder_key.as_ref().is_some_and(|key| planned_folders.contains(key))
                || !hub.concurrency.can_dispatch_work(priority, &isolation, cfg.max_threads, extra_for_pass)
            {
                deferred_by_governor = true;
                if deferred_ids.insert(id) {
                    deferred_this_round = true;
                }
                continue;
            }
            match sources::begin(hub, &cfg.id, &mut tasks[at])? {
                Begin::Go => {
                    admitted_in_pass += 1;
                    if priority == crate::concurrency::Priority::P0Foreground {
                        admitted_p0_in_pass += 1;
                    }
                    if let Some(key) = folder_key {
                        planned_folders.insert(key);
                    }
                }
                // It became held in this pass (a run of its routine just began): another pass gives its place on.
                Begin::Later => {
                    plan.again = true;
                    continue;
                }
                Begin::Gone => {
                    tasks.remove(at);
                    plan.again = true;
                    continue;
                }
            }
            // It goes on where the thread it joins works: a worktree that thread is in is this task's from here.
            // One its thread removed (as the project's rules asked) is gone: the task goes on in its folder.
            let inherited = before.filter(|_| matches!(standing, Standing::Join(_))).and_then(|before| {
                let handed = worktree::hand_on(&mut tasks[before].worktree);
                if handed.is_none() {
                    plan.gone.extend(tasks[before].worktree.clone().filter(|w| w.left == worktree::Left::Gone));
                }
                handed
            });
            // The project the work it follows was in: a task that goes on doesn't carry one of its own.
            let folder = inherited.as_ref().map(|w| w.path.clone()).or_else(|| before.map(|b| tasks[b].folder(cfg)));
            let setup = before.map(|b| tasks[b].setup.clone());
            let task = &mut tasks[at];
            task.status = Status::Working;
            task.execution_round = task.execution_round.saturating_add(1);
            task.started_at = Some(now_ms());
            if let Standing::Join(thread) = standing {
                task.began = began;
                task.thread = Some(thread.clone());
                task.worktree = inherited.or(task.worktree.take());
                keep_setup(task, setup.as_ref());
                // Its actor moves there at the turn's start (`Actor::leave_gone_folder`).
                if let Some(mut row) = hub.store.bot(&thread)?.map(|row| row.config) {
                    let folder = folder.unwrap_or_else(|| task.folder(cfg));
                    super::thread::back_to_folder(hub, folder, &mut row)?;
                }
                plan.join.push((thread, task.clone()));
            } else {
                let mut thread = thread_bot(hub, cfg, task);
                super::plan::prepare_thread(&hub.store, &mut thread, task);
                task.began = false;
                // One it has from before (it gave way, or is tried again) is where its work is.
                task.worktree.take_if(|w| !worktree::usable(w));
                // A bot's own folder keeps all its work in one place, with its versions (`agent::versions`); a routine's
                // run and another bot's request work where the bot said.
                let beside = task.source.own()
                    && !crate::agent::workspace::is_own_or_workflow_folder(&thread, &thread.cwd)
                    && worktree::wanted(task.setup.place, cfg.worktree_mode, &thread.cwd, &others);
                task.place = if task.worktree.is_some() || beside { Place::Worktree } else { Place::Folder };
                task.thread = Some(thread.id.clone());
                {
                    let _g = hub.emit_lock.locked();
                    // As its bot is now: a change saved since `cfg` was read reaches only the threads saved by then
                    // (`bot_changed`, which waits for the box's lock this pass holds).
                    let now = hub.store.bot(&cfg.id)?.map_or_else(|| cfg.clone(), |row| row.config);
                    super::follow(&now, std::slice::from_ref(task), &mut thread);
                    hub.store.save_bot(&thread)?;
                }
                plan.start.push((thread, task.clone()));
            }
        }
        if !deferred_this_round || !has_seat_waiter || !seat_waiter_by_pool.into_iter().any(|waiting| waiting) {
            break;
        }
    }
    for (before, own) in seated.into_iter().zip([true, false]) {
        let pool = if own { tasks::Pool::Own } else { tasks::Pool::Group };
        if let Some(over) = seated_past(before, tasks::in_seats(tasks, pool), cfg.max_threads) {
            tasks::note_over_ceiling(hub, over, tasks::OverCeiling::Dispatch);
        }
    }
    plan.settle = worktree::over(tasks, |thread| turn_runs(hub, thread, over));
    for thread in of(&hub.store, &cfg.id) {
        if tasks::of_thread(tasks, &thread.id).is_some()
            || turn_runs(hub, &thread.id, over)
            || followed_in(tasks, &thread.id)
        {
            continue;
        }
        if !tasks.iter().any(|i| i.thread.as_deref() == Some(&thread.id)) {
            plan.delete.push(thread.id);
        } else if hub.has_actor(&thread.id) {
            plan.end.push(thread.id);
        }
    }
    if deferred_by_governor && !hub.concurrency.note_waiting_bot_if_epoch(&cfg.id, initial_recovery_epoch) {
        plan.again = true;
    }
    Ok(plan)
}

fn task_priority(task: &Task) -> crate::concurrency::Priority {
    use crate::concurrency::Priority;
    match task.source {
        Source::User => Priority::P0Foreground,
        Source::Bot => Priority::P1Interactive,
        Source::Request { .. } => Priority::P2CrossBot,
        Source::Routine { .. } => Priority::P3Routine,
    }
}

fn task_isolation_for_plan(
    hub: &Hub,
    cfg: &BotConfig,
    task: &Task,
    inherited: Option<&Worktree>,
    before_folder: Option<&str>,
    others: &[std::path::PathBuf],
    is_join: bool,
) -> crate::concurrency::WorkIsolation {
    use crate::concurrency::WorkIsolation;
    if task.kind == Kind::Plan {
        return WorkIsolation::ReadOnlyOrChat;
    }
    if is_join {
        let has_wt = inherited.is_some() || task.worktree.as_ref().is_some_and(|w| w.left == worktree::Left::InUse);
        let cwd = inherited.map(|w| w.path.as_str()).or(before_folder).map_or_else(|| task.folder(cfg), str::to_owned);
        if !has_wt && crate::agent::workspace::is_own_or_workflow_folder(cfg, &cwd) {
            return WorkIsolation::ReadOnlyOrChat;
        }
        return WorkIsolation::classify(Some(&cwd), has_wt, false);
    }
    let cwd = match &task.source {
        Source::Routine { id, .. } => hub.routines.folder(id).unwrap_or_else(|| task.folder(cfg)),
        _ => task.folder(cfg),
    };
    if crate::agent::workspace::is_own_or_workflow_folder(cfg, &cwd) {
        return WorkIsolation::ReadOnlyOrChat;
    }
    let has_wt = task.worktree.as_ref().is_some_and(worktree::usable)
        || (task.source.own() && worktree::wanted(task.setup.place, cfg.worktree_mode, &cwd, others));
    WorkIsolation::classify(Some(&cwd), has_wt, false)
}

pub(super) fn task_folder_leased(hub: &Hub, cfg: &BotConfig, task: &Task) -> bool {
    let tasks = tasks::load(&hub.store, &cfg.id);
    folder_leased(hub, cfg, &tasks, &task.id)
}

/// The [`WorkIsolation`] that will decide whether a waiting task can take a work thread: the folder it works in,
/// with the thread-joining rules applied, so it holds no lease it cannot get.
pub(super) fn planned_isolation(
    hub: &Hub,
    cfg: &BotConfig,
    task: &Task,
    before: Option<&Task>,
    others: &[std::path::PathBuf],
    is_join: bool,
) -> crate::concurrency::WorkIsolation {
    task_isolation_for_plan(
        hub,
        cfg,
        task,
        before.and_then(|task| task.worktree.as_ref()).filter(|w| w.left == worktree::Left::InUse),
        before.map(|task| task.folder(cfg)).as_deref(),
        others,
        is_join,
    )
}

/// A waiting task whose folder is taken now, so it waits rather than taking a slot it cannot use.
pub(super) fn folder_leased(hub: &Hub, cfg: &BotConfig, tasks: &[Task], id: &str) -> bool {
    tasks.iter().find(|task| task.id == id).is_some_and(|task| {
        planned_isolation(hub, cfg, task, None, &checkouts(hub, tasks, id), false)
            .shared_folder_key()
            .is_some_and(|key| hub.concurrency.is_folder_leased(&key))
    })
}

/// How many past the ceiling `most` a pass put the bot's work, which took `before` seats and now `after`: none when it
/// seated nothing more (the box may be over it already, by design: a thread the user wrote to after it ended).
fn seated_past(before: usize, after: usize, most: Option<u8>) -> Option<usize> {
    if after > before { tasks::over_ceiling(after, most) } else { None }
}

/// Whether a waiting task of `tasks` goes on in `thread` once a seat is free: it follows the task that thread finished.
/// The thread stays meanwhile, so that task goes on in its session.
fn followed_in(tasks: &[Task], thread: &str) -> bool {
    let finished_there = |waiting: &Task| {
        waiting.after.as_deref().is_some_and(|id| {
            tasks.iter().any(|i| {
                i.id == id
                    && i.status == Status::Done
                    && i.thread.as_deref() == Some(thread)
                    && i.chat.same_chat(&waiting.chat)
            })
        })
    };
    tasks.iter().any(|i| i.status == Status::Waiting && finished_there(i))
}

/// Hands `task` of `bot` to `thread` as its next turn. `first`: the thread is new, and starts here. A routine run's
/// prompt and another bot's request go as they are: they say themselves what the turn is and where its reply goes.
/// Under the box's lock, and only while the task is still on that thread: a Stop since the plan found no turn to stop.
/// The files a user's task starts with are copied before it.
fn begin(hub: &Arc<Hub>, bot: &str, thread: &BotConfig, task: &Task, first: bool) {
    // Copied before the lock, which every bot's box shares: a copy again is harmless.
    let files = if task.source == Source::User { handed(hub, bot, thread, &task.files) } else { Ok(Vec::new()) };
    let posted = {
        let _g = hub.work.boxes.locked();
        if tasks::of_thread(&tasks::load(&hub.store, bot), &thread.id).is_none_or(|on| on.id != task.id) {
            return;
        }
        if first {
            // As saved now: a change of its bot's since it was planned reached the row (`bot_changed`, which this
            // lock orders with), not `thread`, and so did a model switched since (`setThreadModel`, under this lock).
            let saved = hub.store.bot(&thread.id).ok().flatten().map_or_else(|| thread.clone(), |row| row.config);
            hub.spawn_bot(saved);
            sources::watch(hub, bot, &thread.id, task);
        }
        let message = match task.source {
            // The first is what the thread was told, shown folded as sent; a later one is quoted where it happened,
            // in words.
            Source::Bot if first => Ok(json!({"text": prompts::task_prompt(task, true), "from": "host"})),
            Source::Bot => Ok(json!({
                "text": format!("{}\n\n{}", task.title, task.brief),
                "from": "host",
                crate::chat::prompt::TOLD: prompts::task_prompt(task, false),
            })),
            // The user's own words, as the message that opens their thread (`thread`'s turn says who speaks), with
            // the files they started it with.
            // An outside app's words are marked as its own (`external`).
            Source::User => files.map(|files| {
                let mut message = json!({"text": task.brief, "attachments": files});
                // A plan opened from the chat shows the messages it opened with, folded, above its topic.
                if let Some(context) = task.context.as_ref().filter(|_| task.kind == Kind::Plan) {
                    message["planContext"] = context.clone().into();
                }
                if let Some(by) = &task.started_by {
                    by.mark(&mut message, &task.brief);
                }
                message
            }),
            // A bot request placed in the box carries its self-contained prompt in `brief`.
            Source::Request { .. } => Ok(json!({"text": task.brief, "from": "host"})),
            // Its routine's prompt; what the chat passed on while it waited, its agent hears after it.
            Source::Routine { .. } => {
                let mut message = json!({"text": task.brief, "from": "host"});
                if let Some(told) = prompts::run_prompt(task) {
                    message[crate::chat::prompt::TOLD] = told.into();
                }
                Ok(message)
            }
        };
        message.and_then(|message| crate::chat::messages::post(hub, thread, message))
    };
    if let Err(error) = posted {
        host_error!(hub, "couldn't hand work to a thread", thread = %thread.id, error = format!("{error:#}"));
        finished(hub, thread, Outcome::not_dispatched(&error));
    }
}

/// The files the user started a task of `bot`'s with, copied from the bot's uploads to `thread`'s, where the thread
/// reads them; their chat metadata.
/// ponytail: the bot's copies stay until its uploads are cleared, as a chat's do; delete them with the task if they
/// pile up.
fn handed(
    hub: &Arc<Hub>,
    bot: &str,
    thread: &BotConfig,
    files: &[serde_json::Value],
) -> Result<Vec<serde_json::Value>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let owner = hub.store.bot(bot)?.filter(|row| !row.deleted).context("unknown bot")?.config;
    let (from, to) = (crate::chat::uploads::root(&owner), crate::chat::uploads::root(thread));
    for meta in files {
        crate::chat::uploads::copy(&from, &to, meta)?;
    }
    Ok(files.to_vec())
}

/// The checkouts (`worktree::top`) the threads of `tasks` other than `except` work in now, outside a worktree.
fn checkouts(hub: &Hub, tasks: &[Task], except: &str) -> Vec<std::path::PathBuf> {
    let threads = tasks.iter().filter(|i| i.id != except && i.status.live() && !i.in_worktree());
    let folders = threads.filter_map(|i| hub.store.bot(i.thread.as_deref()?).ok().flatten()).map(|row| row.config.cwd);
    folders.filter_map(|cwd| worktree::top(&cwd).map(std::path::Path::to_path_buf)).collect()
}

/// A thread bot for `cfg`: its config (on the threads' own agent, with Thread settings on) with what `task`'s `setup`
/// changes, without what stays with the chat: it works in `task.folder(cfg)` and has no projects.
fn thread_bot(hub: &Hub, cfg: &BotConfig, task: &Task) -> BotConfig {
    let base = BotConfig {
        cwd: task.folder(cfg),
        // Its folder is its own: the bot's projects are the bot's to send work to, with their shared folders.
        projects: Vec::new(),
        shared_folders: std::collections::BTreeMap::new(),
        ..task.setup.over(&fallback::threads(cfg))
    };
    let id = format!("{THREAD_PREFIX}{}", uuid::Uuid::new_v4());
    let mut thread = as_side(cfg, base, id, now_ms());
    thread.group_origin = task.chat.group().map(|group| group.id.clone());
    if task.setup.login_profile.is_none()
        && let Some(profile) = super::rotate::pick(hub, &thread, &thread.id, std::time::Instant::now())
    {
        thread.login_profile = Some(profile).filter(|profile| !profile.is_empty());
        let mut seen = std::collections::HashSet::from([fallback::login::of(&thread)]);
        thread.fallbacks.retain(|fallback| seen.insert(fallback::step_login_for(fallback)));
    }
    thread
}

/// `base` as thread `id` of bot `cfg`: without what stays with the chat, whatever kind of thread it is (a task's
/// here, a group chat in `chat::group::chats`).
pub fn as_side(cfg: &BotConfig, base: BotConfig, id: String, created_at: i64) -> BotConfig {
    BotConfig {
        id,
        thread_of: Some(cfg.id.clone()),
        created_at,
        // Its alerts are its bot's (or its group's): the cards it raises in the chat, and the turn its report starts
        // there.
        notify: Some(false),
        lead: false,
        pinned: false,
        position: 0,
        section: None,
        auto_name: false,
        created_by: None,
        offered_to_network: false,
        reachable_by_assistants: false,
        // Computer use and Manage the team are its bot's (`work::bot_changed` keeps them so): the computer lock
        // (`screen::lock`) and the team lock (`manage::writes`) keep the chat and its threads from clashing.
        computer: cfg.computer,
        manage_team: cfg.manage_team,
        // As its bot's when it starts.
        shared_memory: Some(crate::chat::memory::shared(cfg)),
        // A thread runs no threads of its own.
        thread_agent: None,
        thread_fallbacks: Vec::new(),
        remote_workspace_access: None,
        remote_group_workspace: None,
        thread_mode: None,
        thread_fast_mode: None,
        thread_compaction: None,
        ..base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::calls::context::tests::{bot, hub};
    use crate::chat::work::{FromGroup, tasks::TaskChat};

    fn task(id: &str, status: Status, order: i64) -> Task {
        serde_json::from_value(json!({
            "id": id, "title": id, "brief": "x", "status": status, "order": order, "createdAt": 0,
        }))
        .expect("a task")
    }

    fn after(id: &str, order: i64, before: &str) -> Task {
        Task { after: Some(before.into()), ..task(id, Status::Waiting, order) }
    }

    fn on(thread: &str, task: Task) -> Task {
        Task { thread: Some(thread.into()), ..task }
    }

    fn capacity(free: usize, running: usize) -> Capacity {
        Capacity { free, running, near_limit: false, chat_free: true }
    }

    fn stand(tasks: &[Task], capacity: Capacity, thread: ThreadState) -> Vec<(String, Standing)> {
        standings(tasks, tasks, &capacity, |_| thread, |_| false)
    }

    fn of(standings: &[(String, Standing)]) -> Vec<(&str, &Standing)> {
        standings.iter().map(|(id, s)| (id.as_str(), s)).collect()
    }

    fn in_group(mut task: Task, id: &str) -> Task {
        task.chat = TaskChat::Group(FromGroup { id: id.into(), name: id.into() });
        task
    }

    #[test]
    fn own_and_group_have_independent_seats_and_queue_positions() {
        let hub = hub();
        let cfg = BotConfig { max_threads: Some(1), ..bot("member", "Member", "/tmp") };
        let tasks = [
            task("own", Status::Working, 0),
            task("o1", Status::Waiting, 1),
            in_group(task("g1", Status::Waiting, 2), "a"),
            in_group(task("g2", Status::Waiting, 3), "b"),
            task("o2", Status::Waiting, 4),
        ];
        let own = tasks.iter().filter(|task| task.chat.is_own()).cloned().collect::<Vec<_>>();
        let group = tasks.iter().filter(|task| !task.chat.is_own()).cloned().collect::<Vec<_>>();
        let own_rows = stand(&own, capacity_in_pool(&hub, &cfg, &tasks, None, true), ThreadState::Gone);
        let group_rows = stand(&group, capacity_in_pool(&hub, &cfg, &tasks, None, false), ThreadState::Gone);
        assert_eq!(
            of(&own_rows),
            [("o1", &Standing::Wait(Wait::Next)), ("o2", &Standing::Wait(Wait::Behind { ahead: 1 }))]
        );
        assert_eq!(of(&group_rows), [("g1", &Standing::Start), ("g2", &Standing::Wait(Wait::Next)),]);
        assert_eq!(capacity_in_pool(&hub, &cfg, &tasks, None, true).free, 0, "group tasks do not consume the own seat");
        assert_eq!(
            capacity_in_pool(&hub, &cfg, &tasks, None, false).free,
            1,
            "own tasks do not consume the group seat"
        );
    }

    #[test]
    fn mixed_own_and_group_tasks_compete_for_one_global_slot() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("1"));
        let dir = std::env::temp_dir().join(format!("codync-dispatch-mixed-global-{}", uuid::Uuid::new_v4()));
        let own_dir = dir.join("own");
        let group_dir = dir.join("group");
        std::fs::create_dir_all(&own_dir).expect("mkdir own");
        std::fs::create_dir_all(&group_dir).expect("mkdir group");
        let hub = hub();
        hub.concurrency.set_honor_env_overrides(true);
        let cfg = BotConfig { max_threads: Some(1), ..bot("mixed", "Mixed", dir.to_str().expect("dir str")) };
        hub.store.save_bot(&cfg).expect("saved bot");
        let mut group = in_group(task("group", Status::Waiting, 1), "room");
        group.setup.cwd = Some(group_dir.to_string_lossy().into_owned());
        let own = Task {
            setup: Setup { cwd: Some(own_dir.to_string_lossy().into_owned()), ..Setup::default() },
            ..task("own", Status::Waiting, 0)
        };
        hub.store
            .kv_set(&format!("{}mixed", tasks::PREFIX), &serde_json::to_string(&[own, group]).expect("json"))
            .expect("saved tasks");

        let planned = tasks::change(&hub, "mixed", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned.start.iter().map(|(_, task)| task.id.as_str()).collect::<Vec<_>>(), ["own"]);
        assert_eq!(
            tasks::load(&hub.store, "mixed").iter().find(|task| task.id == "group").map(|task| task.status),
            Some(Status::Waiting)
        );
        assert_eq!(hub.concurrency.status().active_count, 0, "planning never leases a global slot");

        // Once the admitted own turn has acquired the only global slot, the group side must wait;
        // releasing that slot must let the other bucket through on the next dispatch pass.
        let own_permit = hub
            .concurrency
            .try_acquire(crate::concurrency::Priority::P0Foreground, &crate::concurrency::WorkIsolation::ReadOnlyOrChat)
            .expect("the admitted own turn takes the only global slot");
        let blocked = tasks::change(&hub, "mixed", |tasks| plan(&hub, &cfg, tasks, None)).expect("blocked plan");
        assert!(blocked.start.is_empty(), "group work waits while own work holds global cap 1");
        drop(own_permit);
        let admitted = tasks::change(&hub, "mixed", |tasks| plan(&hub, &cfg, tasks, None)).expect("released plan");
        assert_eq!(admitted.start.iter().map(|(_, task)| task.id.as_str()).collect::<Vec<_>>(), ["group"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_group_task_thread_keeps_its_group_origin() {
        let hub = hub();
        let cfg = bot("group-member", "Member", "/tmp");
        let mut task = task("group-task", Status::Waiting, 0);
        task.chat = TaskChat::Group(FromGroup { id: "group-a".into(), name: "Group A".into() });

        let thread = thread_bot(&hub, &cfg, &task);

        assert_eq!(thread.group_origin.as_deref(), Some("group-a"));
    }

    #[test]
    fn a_thread_gets_its_bots_computer_use_and_manage_the_team() {
        let on = BotConfig { computer: true, manage_team: true, ..bot("b", "Bot", "/tmp") };
        let hub = hub();
        let thread = thread_bot(&hub, &on, &task("a", Status::Waiting, 0));
        assert_eq!((thread.computer, thread.manage_team), (true, true));
        let thread = thread_bot(&hub, &bot("b", "Bot", "/tmp"), &task("a", Status::Waiting, 0));
        assert_eq!((thread.computer, thread.manage_team), (false, false));
    }

    #[test]
    fn waiting_tasks_start_in_order_up_to_the_free_places_and_the_rest_say_how_far_back_they_are() {
        let tasks = [
            task("c", Status::Waiting, 3),
            task("a", Status::Waiting, -1),
            on("t1", task("w", Status::Working, 0)),
            task("b", Status::Waiting, 2),
            task("d", Status::Waiting, 4),
            task("old", Status::Done, 1),
        ];
        let standings = stand(&tasks, capacity(1, 1), ThreadState::Gone);
        assert_eq!(
            of(&standings),
            [
                ("a", &Standing::Start),
                ("b", &Standing::Wait(Wait::Next)),
                ("c", &Standing::Wait(Wait::Behind { ahead: 1 })),
                ("d", &Standing::Wait(Wait::Behind { ahead: 2 })),
            ]
        );
        let none = stand(&tasks, capacity(0, 1), ThreadState::Gone);
        assert_eq!(none[0], ("a".into(), Standing::Wait(Wait::Next)), "nothing is refused for being over the ceiling");
    }

    #[test]
    fn a_task_that_would_go_on_in_its_thread_waits_for_a_seat_first_in_line() {
        // Every seat is taken: the thread of `a` is idle, and going on there would make one more than the ceiling.
        let tasks = [on("t1", task("a", Status::Done, 0)), task("b", Status::Waiting, 1), after("c", 2, "a")];
        let standings = stand(&tasks, capacity(0, 2), ThreadState::Idle);
        assert_eq!(
            of(&standings),
            [("b", &Standing::Wait(Wait::Behind { ahead: 1 })), ("c", &Standing::Wait(Wait::Next))],
            "it takes the next seat, ahead of the ordinary task"
        );
        // A follow-up of a thread the user started takes no seat, so it goes on at once.
        let user = Task { source: Source::User, ..after("c", 2, "a") };
        let tasks = [on("t1", Task { source: Source::User, ..task("a", Status::Done, 0) }), user];
        assert_eq!(stand(&tasks, capacity(0, 2), ThreadState::Idle)[0].1, Standing::Join("t1".into()));
    }

    #[test]
    fn only_a_pass_that_seats_work_past_the_ceiling_counts_as_one() {
        assert_eq!(seated_past(1, 2, Some(1)), Some(1), "it started work past the ceiling");
        assert_eq!(seated_past(0, 1, Some(1)), None, "at the ceiling");
        assert_eq!(seated_past(2, 2, Some(1)), None, "over it already (a reopened thread), it seated nothing more");
        assert_eq!(seated_past(3, 2, Some(1)), None, "work left");
        assert_eq!(seated_past(1, 9, None), None, "no ceiling to pass");
    }

    #[test]
    fn a_thread_with_a_follow_up_waiting_for_a_seat_stays() {
        let tasks = [on("t1", task("a", Status::Done, 0)), after("c", 2, "a"), on("t2", task("d", Status::Done, 1))];
        assert!(followed_in(&tasks, "t1"), "c goes on there once a seat is free");
        assert!(!followed_in(&tasks, "t2"), "nothing follows d: its thread ends");
        let stopped = [on("t1", task("a", Status::Stopped, 0)), after("c", 2, "a")];
        assert!(!followed_in(&stopped, "t1"), "c is an ordinary task: it starts in a thread of its own");
    }

    #[test]
    fn a_users_thread_starts_past_the_ceiling_and_the_bots_own_turn_but_not_near_the_usage_limit() {
        let user = |id: &str, order: i64| Task { source: Source::User, ..task(id, Status::Waiting, order) };
        let tasks = [task("a", Status::Waiting, 1), user("u", 2), task("b", Status::Waiting, 3)];
        let full = Capacity { chat_free: false, ..capacity(0, 1) };
        let standings = stand(&tasks, full, ThreadState::Gone);
        let expected = [
            ("a", &Standing::Wait(Wait::Next)),
            ("u", &Standing::Start),
            ("b", &Standing::Wait(Wait::Behind { ahead: 1 })),
        ];
        assert_eq!(of(&standings), expected, "it takes no place in the bot's queue");
        let near = Capacity { near_limit: true, ..capacity(0, 1) };
        assert_eq!(stand(&tasks, near, ThreadState::Gone)[1].1, Standing::Wait(Wait::Usage));
    }

    #[test]
    fn a_new_thread_waits_for_the_bots_own_turn_to_end() {
        let tasks = [task("a", Status::Waiting, 1)];
        let busy = Capacity { chat_free: false, ..capacity(3, 0) };
        assert_eq!(stand(&tasks, busy, ThreadState::Gone)[0].1, Standing::Wait(Wait::Next));
    }

    #[test]
    fn near_the_usage_limit_one_thread_runs_at_a_time() {
        let tasks = [task("a", Status::Waiting, 1), task("b", Status::Waiting, 2)];
        let near = Capacity { near_limit: true, ..capacity(3, 0) };
        let standings = stand(&tasks, near, ThreadState::Gone);
        assert_eq!(of(&standings), [("a", &Standing::Start), ("b", &Standing::Wait(Wait::Usage))]);
        // A seat is free, but a thread runs.
        let asking = Capacity { near_limit: true, ..capacity(1, 1) };
        assert_eq!(stand(&tasks, asking, ThreadState::Gone)[0].1, Standing::Wait(Wait::Usage));
        // No ceiling (`maxThreads` null): every task starts, but near the limit still one at a time.
        let three = [task("a", Status::Waiting, 1), task("b", Status::Waiting, 2), task("c", Status::Waiting, 3)];
        let unlimited = capacity(usize::MAX, 0);
        assert!(stand(&three, unlimited, ThreadState::Gone).iter().all(|(_, s)| *s == Standing::Start));
        let near = Capacity { near_limit: true, ..unlimited };
        let standings = stand(&three, near, ThreadState::Gone);
        assert_eq!(standings.iter().filter(|(_, s)| *s == Standing::Start).count(), 1, "one at a time");
        // Every seat taken: they wait for a seat, which the guard has nothing to do with.
        let full = Capacity { near_limit: true, ..capacity(0, 1) };
        let standings = stand(&tasks, full, ThreadState::Gone);
        assert_eq!(
            of(&standings),
            [("a", &Standing::Wait(Wait::Next)), ("b", &Standing::Wait(Wait::Behind { ahead: 1 }))]
        );
    }

    #[test]
    fn a_task_the_user_starts_anyway_runs_beside_another_near_the_usage_limit() {
        let anyway = Task { past_limit: true, ..task("b", Status::Waiting, 2) };
        let tasks = [task("a", Status::Waiting, 1), anyway, task("c", Status::Waiting, 3)];
        let near = Capacity { near_limit: true, ..capacity(3, 1) };
        let standings = stand(&tasks, near, ThreadState::Gone);
        let waits = Standing::Wait(Wait::Usage);
        assert_eq!(of(&standings), [("a", &waits), ("b", &Standing::Start), ("c", &waits)]);
    }

    #[test]
    fn a_bot_that_doesnt_slow_down_near_the_usage_limit_runs_up_to_its_ceiling() {
        let hub = hub();
        let resets = now_ms() / 1000 + 3600;
        let five_hour = json!({"used_percentage": 91, "resets_at": resets});
        crate::usage::ingest_statusline(&hub, None, &json!({"rate_limits": {"five_hour": five_hour}}));
        let full_speed = BotConfig { backend: "claude".into(), ..bot("b", "Bot", "/tmp") };
        assert!(!capacity_in_pool(&hub, &full_speed, &[], None, true).near_limit, "off unless turned on");
        let slows = BotConfig { slow_near_limit: true, ..full_speed };
        assert!(capacity_in_pool(&hub, &slows, &[], None, true).near_limit);
        let later = BotConfig { slow_near_limit_percent: 95, ..slows };
        assert!(!capacity_in_pool(&hub, &later, &[], None, true).near_limit, "the user's percent, not 75");
    }

    #[test]
    fn a_task_follows_another_into_its_thread_once_that_thread_is_idle() {
        let working = [on("t1", task("a", Status::Working, 0)), after("b", 1, "a")];
        assert_eq!(stand(&working, capacity(2, 1), ThreadState::Busy)[0].1, Standing::Wait(Wait::After));

        let done = [on("t1", task("a", Status::Done, 0)), after("b", 1, "a"), after("c", 2, "a")];
        let standings = stand(&done, capacity(3, 0), ThreadState::Idle);
        assert_eq!(
            of(&standings),
            [("b", &Standing::Join("t1".into())), ("c", &Standing::Wait(Wait::After))],
            "one task at a time in a session"
        );
        assert_eq!(stand(&done, capacity(3, 0), ThreadState::Busy)[0].1, Standing::Wait(Wait::After));

        // The thread that would take it is gone, or what it followed failed or was stopped: an ordinary task.
        assert_eq!(stand(&done, capacity(3, 0), ThreadState::Gone)[0].1, Standing::Start);
        let stopped = [on("t1", task("a", Status::Stopped, 0)), after("b", 1, "a")];
        assert_eq!(stand(&stopped, capacity(3, 0), ThreadState::Idle)[0].1, Standing::Start);
        let dropped = [after("b", 1, "a")];
        assert_eq!(stand(&dropped, capacity(3, 0), ThreadState::Idle)[0].1, Standing::Start);
        // What it follows hasn't started yet.
        let waiting = [task("a", Status::Waiting, 5), after("b", 1, "a")];
        let standings = stand(&waiting, capacity(1, 0), ThreadState::Gone);
        assert_eq!(of(&standings), [("b", &Standing::Wait(Wait::After)), ("a", &Standing::Start)]);
    }

    #[tokio::test]
    async fn a_task_after_its_predecessor_in_the_same_chat_goes_on_in_that_thread() {
        let hub = hub();
        let dir = std::env::temp_dir().join(format!("codync-after-join-{}", uuid::Uuid::new_v4()));
        let own_dir = dir.join("own");
        let group_dir = dir.join("group");
        std::fs::create_dir_all(&own_dir).expect("mkdir own");
        std::fs::create_dir_all(&group_dir).expect("mkdir group");
        let cfg = BotConfig { max_threads: None, ..bot("b-join", "Join", dir.to_str().expect("dir")) };
        hub.store.save_bot(&cfg).expect("bot");
        for thread in ["own-thread", "group-thread"] {
            hub.store
                .save_bot(&BotConfig { id: thread.into(), thread_of: Some("b-join".into()), ..cfg.clone() })
                .expect("thread");
            hub.attach_bot_for_test(thread);
        }
        let cwd = |dir: &std::path::Path| Setup { cwd: Some(dir.to_string_lossy().into_owned()), ..Setup::default() };
        let own_before = Task { setup: cwd(&own_dir), ..on("own-thread", task("own-a", Status::Done, 0)) };
        let own_next = Task { setup: cwd(&own_dir), ..after("own-b", 1, "own-a") };
        let group_before =
            Task { setup: cwd(&group_dir), ..in_group(on("group-thread", task("group-a", Status::Done, 2)), "g1") };
        let group_next = Task { setup: cwd(&group_dir), ..in_group(after("group-b", 3, "group-a"), "g1") };
        hub.store
            .kv_set(
                &format!("{}b-join", tasks::PREFIX),
                &serde_json::to_string(&[own_before, own_next, group_before, group_next]).expect("json"),
            )
            .expect("tasks");

        let planned = tasks::change(&hub, "b-join", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        let mut joined: Vec<(&str, &str)> =
            planned.join.iter().map(|(thread, task)| (thread.as_str(), task.id.as_str())).collect();
        joined.sort_unstable();
        assert_eq!(joined, [("group-thread", "group-b"), ("own-thread", "own-b")]);
        assert!(planned.start.is_empty(), "both go on in a thread of their own chat");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn after_plan_keeps_a_renamed_groups_waiter_then_joins_its_original_thread() {
        let hub = hub();
        let dir = std::env::temp_dir();
        let cfg = BotConfig { max_threads: Some(1), ..bot("rename-owner", "Member", dir.to_str().expect("temp")) };
        hub.store.save_bot(&cfg).expect("owner");
        let thread = BotConfig {
            id: "rename-thread".into(),
            thread_of: Some(cfg.id.clone()),
            group_origin: Some("g1".into()),
            ..cfg.clone()
        };
        hub.store.save_bot(&thread).expect("thread");
        let _receiver = hub.attach_bot_for_test(&thread.id);
        let mut before = in_group(on(&thread.id, task("rename-before", Status::Working, 0)), "g1");
        let mut next = in_group(after("rename-after", 1, &before.id), "g1");
        before.status = Status::Working;
        if let TaskChat::Group(group) = &mut before.chat {
            group.name = "Old name".into();
        }
        if let TaskChat::Group(group) = &mut next.chat {
            group.name = "New name".into();
        }
        tasks::change(&hub, &cfg.id, |rows| {
            rows.extend([before, next]);
            Ok(())
        })
        .expect("persist before and after rename snapshots");
        let waiting = tasks::change(&hub, &cfg.id, |rows| plan(&hub, &cfg, rows, None)).expect("waiting plan");
        assert!(waiting.start.is_empty());
        assert!(waiting.join.is_empty());
        let rows = tasks::load(&hub.store, &cfg.id);
        assert_eq!(
            stand(&rows, capacity(0, 1), ThreadState::Busy),
            [("rename-after".into(), Standing::Wait(Wait::After))]
        );
        tasks::change(&hub, &cfg.id, |rows| {
            rows[0].status = Status::Done;
            Ok(())
        })
        .expect("predecessor finished");
        let rows = tasks::load(&hub.store, &cfg.id);
        assert!(followed_in(&rows, &thread.id), "keep the original thread while its renamed-group successor waits");
        let mut foreign = rows[1].clone();
        foreign.chat = TaskChat::Group(FromGroup { id: "g2".into(), name: "Old name".into() });
        assert!(!followed_in(&[rows[0].clone(), foreign], &thread.id), "a different id cannot retain the thread");
        let joined = tasks::change(&hub, &cfg.id, |rows| plan(&hub, &cfg, rows, None)).expect("join plan");
        assert!(joined.start.is_empty(), "renaming never creates a new thread");
        assert_eq!(joined.join.len(), 1);
        assert_eq!(joined.join[0].0, thread.id);
        assert_eq!(joined.join[0].1.id, "rename-after");
        assert_eq!(joined.join[0].1.status, Status::Working);
        assert_eq!(joined.join[0].1.thread.as_deref(), Some(thread.id.as_str()));
    }

    #[tokio::test]
    async fn a_legacy_after_across_chats_waits_and_leaves_its_pool_working() {
        let hub = hub();
        let dir = std::env::temp_dir().join(format!("codync-after-legacy-{}", uuid::Uuid::new_v4()));
        let own_dir = dir.join("own");
        let group_dir = dir.join("group");
        std::fs::create_dir_all(&own_dir).expect("mkdir own");
        std::fs::create_dir_all(&group_dir).expect("mkdir group");
        let cfg = BotConfig { max_threads: None, ..bot("b-legacy", "Legacy", dir.to_str().expect("dir")) };
        hub.store.save_bot(&cfg).expect("bot");
        hub.store
            .save_bot(&BotConfig { id: "group-thread".into(), thread_of: Some("b-legacy".into()), ..cfg.clone() })
            .expect("thread");
        hub.attach_bot_for_test("group-thread");
        // Saved before admission refused cross-chat after: it names a group task, from the own chat, ahead of a task
        // with nothing to wait for.
        let cwd = |dir: &std::path::Path| Setup { cwd: Some(dir.to_string_lossy().into_owned()), ..Setup::default() };
        let done =
            Task { setup: cwd(&group_dir), ..in_group(on("group-thread", task("group-done", Status::Done, 0)), "g1") };
        let legacy = Task { setup: cwd(&own_dir), ..after("own-legacy", 1, "group-done") };
        let ordinary = Task { setup: cwd(&own_dir), ..task("own-ok", Status::Waiting, 2) };
        hub.store
            .kv_set(
                &format!("{}b-legacy", tasks::PREFIX),
                &serde_json::to_string(&[done, legacy, ordinary]).expect("json"),
            )
            .expect("tasks");

        let planned = tasks::change(&hub, "b-legacy", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned.start.iter().map(|(_, task)| task.id.as_str()).collect::<Vec<_>>(), ["own-ok"]);
        assert!(planned.join.is_empty(), "it never joins the other chat's thread");
        let stored = tasks::load(&hub.store, "b-legacy");
        let legacy = stored.iter().find(|task| task.id == "own-legacy").expect("kept");
        assert_eq!(legacy.status, Status::Waiting, "a foreign after waits for a person to settle it");
        assert!(legacy.thread.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_task_that_cant_start_yet_leaves_its_place_to_the_ones_behind_it() {
        // A routine's next runs wait for the one under way: the bot's ordinary task behind them starts.
        let tasks = [task("r1", Status::Waiting, 0), task("r2", Status::Waiting, 1), task("b", Status::Waiting, 2)];
        let standings = standings(&tasks, &tasks, &capacity(1, 1), |_| ThreadState::Gone, |i| i.id.starts_with('r'));
        assert_eq!(
            of(&standings),
            [("r1", &Standing::Wait(Wait::Next)), ("r2", &Standing::Wait(Wait::Next)), ("b", &Standing::Start)]
        );
    }

    #[test]
    fn an_idle_thread_keeps_its_place_for_the_task_that_follows() {
        // One thread at once: the thread of `a` is idle and `c` follows `a`, so the ordinary `b` ahead of it still waits.
        let tasks = [on("t1", task("a", Status::Done, 0)), task("b", Status::Waiting, 1), after("c", 2, "a")];
        let standings = stand(&tasks, capacity(1, 0), ThreadState::Idle);
        assert_eq!(of(&standings), [("b", &Standing::Wait(Wait::Next)), ("c", &Standing::Join("t1".into()))]);
    }

    #[test]
    fn work_stopped_before_its_thread_started_never_reaches_it() {
        let hub = hub();
        let cfg = bot("b1", "Mika", "/tmp");
        hub.store.save_bot(&cfg).expect("saved");
        crate::chat::work::put_working_for_test(&hub.store, "b1", "thread-1");
        let planned = tasks::load(&hub.store, "b1").remove(0);
        // A Stop between the plan and the start: no actor yet to tell.
        tasks::change(&hub, "b1", |tasks| {
            tasks[0].status = Status::Stopped;
            Ok(())
        })
        .expect("stopped");
        let thread = BotConfig { id: "thread-1".into(), thread_of: Some("b1".into()), ..cfg };
        begin(&hub, "b1", &thread, &planned, true);
        assert!(!hub.has_actor("thread-1"), "it never starts");
    }

    #[test]
    fn work_tried_again_waits_while_its_worktree_is_looked_over() {
        let hub = hub();
        hub.store.save_bot(&BotConfig { max_threads: Some(2), ..bot("b1", "Mika", "/tmp") }).expect("saved");
        let worktree = json!({"branch": "codync/t", "path": "/w", "cwd": "/w", "base": "abc", "left": "settling"});
        let waiting = json!({"id": "i1", "title": "Work", "brief": "x", "status": "waiting", "order": 1,
            "createdAt": 0, "worktree": worktree});
        hub.store.kv_set(&format!("{}b1", tasks::PREFIX), &json!([waiting]).to_string()).expect("saved");
        run(&hub, "b1", None);
        assert_eq!(tasks::load(&hub.store, "b1")[0].status, Status::Waiting);
    }

    #[test]
    fn failed_task_is_persisted_waiting_then_readmitted_with_a_new_execution_round() {
        let hub = hub();
        let cfg = bot("b1", "Member", "/tmp");
        hub.store.save_bot(&cfg).expect("bot");
        let task = Task {
            status: Status::Working,
            thread: Some("old-thread".into()),
            execution_round: 1,
            ..Task::waiting("Retry", "brief", None, None, 0)
        };
        let id = task.id.clone();
        tasks::change(&hub, "b1", |tasks| {
            tasks.push(task);
            Ok(())
        })
        .expect("save");
        tasks::change(&hub, "b1", |tasks| {
            assert!(
                super::super::end(
                    tasks,
                    "old-thread",
                    Outcome::Failed(super::super::Failure::TimedOut, "timeout".into())
                )
                .is_none()
            );
            Ok(())
        })
        .expect("retry CAS");
        let waiting = tasks::load(&hub.store, "b1");
        assert_eq!((waiting[0].status, waiting[0].auto_retries, waiting[0].execution_round), (Status::Waiting, 1, 1));
        let planned = tasks::change(&hub, "b1", |tasks| plan(&hub, &cfg, tasks, None)).expect("readmit");
        let (_, admitted) = &planned.start[0];
        assert_eq!(admitted.id, id);
        assert_eq!((admitted.status, admitted.auto_retries, admitted.execution_round), (Status::Working, 1, 2));
        assert_ne!(admitted.thread.as_deref(), Some("old-thread"));
    }

    #[test]
    fn a_routines_next_run_gives_its_place_to_the_task_behind_it() {
        let hub = hub();
        let cfg = BotConfig { max_threads: Some(2), ..bot("b1", "Mika", "/tmp") };
        hub.store.save_bot(&cfg).expect("saved");
        let routine = json!({"name": "Check", "instruction": "x", "triggers": [{"type": "interval", "seconds": 1800}]});
        let routine =
            hub.routines.save(&hub, "b1", &routine).expect("saved")["routine"]["id"].as_str().map(str::to_owned);
        let routine = routine.expect("its id");
        let run = |n: usize| {
            let run = hub.routines.enqueue(&hub.store, "b1", &routine, json!({}), Some(format!("d{n}")), false);
            let run = run.expect("queued")["run"]["id"].as_str().map(str::to_owned).expect("its id");
            let source = Source::Routine { id: routine.clone(), run };
            Task { source, order: i64::try_from(n).expect("small"), ..Task::waiting("Check", "", None, None, 0) }
        };
        let ordinary = Task { order: 2, ..Task::waiting("Dig", "x", None, None, 0) };
        let box_ = [run(0), run(1), ordinary];
        let ids: Vec<String> = box_.iter().map(|i| i.id.clone()).collect();
        hub.store.kv_set(&format!("{}b1", tasks::PREFIX), &serde_json::to_string(&box_).expect("json")).expect("saved");
        let pass = || tasks::change(&hub, "b1", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        let started = |p: &Plan| p.start.iter().map(|(_, task)| task.id.clone()).collect::<Vec<_>>();

        let first = pass();
        assert_eq!((started(&first), first.again), (vec![ids[0].clone()], true), "the second run waits for the first");
        let shown = tasks::shown(&hub, &cfg);
        let wait = shown.iter().find(|i| i.task.id == ids[1]).and_then(|i| i.wait);
        assert_eq!(wait, Some(Wait::Next));
        assert_eq!(started(&pass()), [ids[2].clone()], "the task behind it takes the free thread");
    }

    #[test]
    fn a_new_thread_is_approved_as_its_bot_is_as_it_is_saved() {
        let hub = hub();
        let dir_a = std::env::temp_dir().join(format!("codync-approval-a-{}", uuid::Uuid::new_v4()));
        let dir_b = std::env::temp_dir().join(format!("codync-approval-b-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir_a).expect("mkdir a");
        std::fs::create_dir_all(&dir_b).expect("mkdir b");
        // Thread settings: the threads run on Codex, a thread the user starts on Claude runs on the bot's own agent.
        let codex: crate::store::Fallback = serde_json::from_value(json!({"backend": "codex"})).expect("a step");
        let read =
            BotConfig { max_threads: Some(2), thread_agent: Some(codex), ..bot("b1", "Mika", dir_a.to_str().unwrap()) };
        // Saved after the dispatcher read the bot: Bypass permissions reaches the threads it starts.
        let now = BotConfig { mode: Some("bypassPermissions".into()), ..read.clone() };
        hub.store.save_bot(&now).expect("saved");
        let on_claude = Setup {
            cwd: Some(dir_b.to_string_lossy().into_owned()),
            backend: Some("claude".into()),
            ..Setup::default()
        };
        let box_ = [
            Task::waiting("Dig", "x", None, None, 0),
            Task { setup: on_claude, ..Task::waiting("Fix", "x", None, None, 0) },
        ];
        hub.store.kv_set(&format!("{}b1", tasks::PREFIX), &serde_json::to_string(&box_).expect("json")).expect("saved");
        let planned = tasks::change(&hub, "b1", |tasks| plan(&hub, &read, tasks, None)).expect("planned");
        let modes: Vec<_> =
            planned.start.iter().map(|(thread, _)| (thread.backend.as_str(), thread.mode.as_deref())).collect();
        assert_eq!(modes, [("codex", Some("bypassPermissions")), ("claude", Some("bypassPermissions"))]);
        let saved = |thread: &BotConfig| hub.store.bot(&thread.id).expect("read").expect("saved").config.mode;
        assert!(planned.start.iter().all(|(thread, _)| saved(thread) == thread.mode), "saved as it starts");
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn a_thread_still_stopping_keeps_its_place() {
        let hub = hub();
        let cfg = BotConfig { max_threads: Some(1), ..bot("b1", "Mika", "/tmp") };
        hub.store.save_bot(&cfg).expect("saved");
        let thread = BotConfig { id: "thread-1".into(), thread_of: Some("b1".into()), ..cfg.clone() };
        hub.store.save_bot(&thread).expect("saved");
        hub.set_runtime("thread-1", |rt| rt.status = BotStatus::Working);
        let replaced = [on("thread-1", task("a", Status::Stopped, 0)), task("b", Status::Waiting, 1)];
        let p = capacity_in_pool(&hub, &cfg, &replaced, None, true);
        assert_eq!((p.free, p.running), (0, 1), "the replacement waits for it");
        assert_eq!(capacity_in_pool(&hub, &cfg, &replaced, Some("thread-1"), true).free, 1, "its turn is over");
    }

    #[test]
    fn a_thread_waiting_on_the_user_keeps_its_seat_so_its_answer_never_passes_the_ceiling() {
        // As on 2026-11-29: five seats, five threads working, one of them on an approval card. The next task waited.
        let hub = hub();
        let cfg = BotConfig { max_threads: Some(5), ..bot("b1", "Mika", "/tmp") };
        hub.store.save_bot(&cfg).expect("saved");
        let mut box_: Vec<Task> =
            (0..5).map(|n| on(&format!("thread-{n}"), task(&format!("w{n}"), Status::Working, n))).collect();
        box_.push(task("next", Status::Waiting, 9));
        hub.set_runtime("thread-2", |rt| rt.status = BotStatus::NeedsYou);
        let p = capacity_in_pool(&hub, &cfg, &box_, None, true);
        assert_eq!((p.free, p.running), (0, 5), "every seat is taken, the asking thread's too");
        assert_eq!(stand(&box_, p, ThreadState::Gone), [("next".to_owned(), Standing::Wait(Wait::Next))]);
        // A thread the user started takes no seat, asking or not.
        box_[4].source = Source::User;
        assert_eq!(capacity_in_pool(&hub, &cfg, &box_, None, true).free, 1);
        // A lower ceiling than what works starts nothing.
        let lowered = BotConfig { max_threads: Some(3), ..cfg };
        assert_eq!(capacity_in_pool(&hub, &lowered, &box_, None, true).free, 0);
        // No ceiling: always room.
        let unlimited = BotConfig { max_threads: None, ..lowered };
        assert_eq!(capacity_in_pool(&hub, &unlimited, &box_, None, true).free, usize::MAX);
    }

    #[test]
    fn work_that_goes_on_in_a_thread_keeps_the_project_and_approvals_of_the_work_before_it() {
        let cfg = bot("b1", "Mika", "/tmp");
        let plan = tasks::Approval { mode: Some("plan".into()) };
        let first = Task {
            setup: Setup {
                cwd: Some("/projects/api".into()),
                backend: Some("codex".into()),
                approval: Some(plan.clone()),
                fast_mode: Some(true),
                compaction: Some(codync_mem::compaction::Threshold::Early),
                ..Setup::default()
            },
            ..task("a", Status::Done, 0)
        };
        let mut second = task("b", Status::Waiting, 1);
        keep_setup(&mut second, Some(&first.setup));
        let mut third = task("c", Status::Waiting, 2);
        keep_setup(&mut third, Some(&second.setup));
        assert_eq!(third.folder(&cfg), "/projects/api", "down a chain of work that follows");
        // The thread keeps the approvals the user started it with once the first task leaves the box, with the agent
        // they are for, should the task be tried again in a thread of its own.
        assert_eq!((third.setup.approval, third.setup.backend.as_deref()), (Some(plan), Some("codex")));
        // And the Fast mode and compaction picked in its model panel (`setThreadOptions`), as `tasks::own_of` reads them.
        assert_eq!(
            (third.setup.fast_mode, third.setup.compaction),
            (Some(true), Some(codync_mem::compaction::Threshold::Early))
        );
        let mut own = Task {
            setup: Setup { cwd: Some("/projects/web".into()), ..Setup::default() },
            ..task("d", Status::Waiting, 3)
        };
        keep_setup(&mut own, Some(&first.setup));
        assert_eq!(own.folder(&cfg), "/projects/web", "one it was given stays");
    }

    #[test]
    fn why_a_task_waits_reads_as_the_wire_says() {
        assert_eq!(json!(Wait::Next), json!({"kind": "next"}));
        assert_eq!(json!(Wait::Behind { ahead: 2 }), json!({"kind": "behind", "ahead": 2}));
        assert_eq!(json!(Wait::After), json!({"kind": "after"}));
        assert_eq!(json!(Wait::Usage), json!({"kind": "usage"}));
    }
    #[test]
    fn dispatch_again_stops_at_max_depth() {
        let hub = hub();
        let cfg = BotConfig { max_threads: Some(1), ..bot("b-depth", "Depth", "/tmp") };
        hub.store.save_bot(&cfg).expect("saved");
        let missing_dir = std::env::temp_dir().join(format!("codync-missing-dir-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&missing_dir).expect("mkdir");
        let routine = json!({
            "name": "MissingDir",
            "instruction": "x",
            "folder": missing_dir.to_str().unwrap(),
            "triggers": [{"type": "interval", "seconds": 1800}]
        });
        let routine_id = hub.routines.save(&hub, "b-depth", &routine).expect("saved")["routine"]["id"]
            .as_str()
            .expect("routine id")
            .to_owned();
        let box_: Vec<Task> = (0..6)
            .map(|n| {
                let run_id = hub
                    .routines
                    .enqueue(&hub.store, "b-depth", &routine_id, json!({}), Some(format!("d{n}")), false)
                    .expect("queued")["run"]["id"]
                    .as_str()
                    .expect("run id")
                    .to_owned();
                Task {
                    source: Source::Routine { id: routine_id.clone(), run: run_id },
                    order: n,
                    ..Task::waiting("MissingDir", "", None, None, 0)
                }
            })
            .collect();
        hub.store
            .kv_set(&format!("{}b-depth", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("saved");
        std::fs::remove_dir_all(&missing_dir).expect("rmdir");
        run(&hub, "b-depth", None);
        // With MAX_DISPATCH_DEPTH = 4, only 4 passes run (4 tasks removed by Begin::Gone, 2 remain).
        let remaining = tasks::load(&hub.store, "b-depth");
        assert_eq!(remaining.len(), 2, "must stop at MAX_DISPATCH_DEPTH=4 passes instead of recursing forever");
    }

    #[test]
    fn concurrency_caps_respect_env_override_default_16_and_shared_folder_without_backpressure_shedding() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("2"));

        let dir = std::env::temp_dir().join(format!("codync-dispatch-auto-{}", uuid::Uuid::new_v4()));
        let sub_a = dir.join("a");
        let sub_b = dir.join("b");
        let sub_c = dir.join("c");
        std::fs::create_dir_all(&sub_a).expect("mkdir a");
        std::fs::create_dir_all(&sub_b).expect("mkdir b");
        std::fs::create_dir_all(&sub_c).expect("mkdir c");
        let hub = hub();
        hub.concurrency.set_honor_env_overrides(true);
        let cfg = BotConfig { max_threads: None, ..bot("b-auto", "Auto", dir.to_str().unwrap()) };
        hub.store.save_bot(&cfg).expect("saved");

        let with_dir = |title: &str, folder: &std::path::Path, order: i64| Task {
            setup: Setup { cwd: Some(folder.to_string_lossy().into_owned()), ..Setup::default() },
            order,
            ..Task::waiting(title, "x", None, None, 0)
        };
        let box_ = [with_dir("t1", &sub_a, 0), with_dir("t2", &sub_b, 1), with_dir("t3", &sub_c, 2)];
        hub.store
            .kv_set(&format!("{}b-auto", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-auto", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned.start.len(), 2, "max_threads=None must respect explicit CODYNC_MAX_CONCURRENCY (2)");
        assert_eq!(
            tasks::load(&hub.store, "b-auto").iter().filter(|t| t.status == Status::Waiting).count(),
            1,
            "third task remains Waiting"
        );

        // Live folder lease defers a P0 task on the same folder, and dropping the lease allows wake.
        let iso_dir = crate::concurrency::WorkIsolation::SharedFolder(dir.clone());
        let lease = hub
            .concurrency
            .try_acquire(crate::concurrency::Priority::P1Interactive, &iso_dir)
            .expect("acquire folder lease");
        let user_task = Task { source: Source::User, order: 3, ..Task::waiting("u1", "x", None, None, 0) };
        hub.store
            .kv_set(&format!("{}b-auto", tasks::PREFIX), &serde_json::to_string(&[user_task]).expect("json"))
            .expect("saved");
        let deferred = tasks::change(&hub, "b-auto", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert!(deferred.start.is_empty(), "same-folder lease must defer even P0 task");
        drop(lease);
        let resumed = tasks::change(&hub, "b-auto", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(resumed.start.len(), 1, "releasing folder lease admits deferred task");

        // Backpressure telemetry no longer sheds P3 routine: both R and P0 plan under cap=2.
        hub.concurrency.record_backpressure(crate::concurrency::BackpressureKind::UsageLimit, "claude");
        hub.concurrency.record_backpressure(crate::concurrency::BackpressureKind::UsageLimit, "claude");
        let routine = json!({"name": "Check", "instruction": "x", "triggers": [{"type": "interval", "seconds": 1800}]});
        let routine_id = hub.routines.save(&hub, "b-auto", &routine).expect("saved")["routine"]["id"]
            .as_str()
            .expect("id")
            .to_owned();
        let run_id = hub
            .routines
            .enqueue(&hub.store, "b-auto", &routine_id, json!({}), Some("d0".into()), false)
            .expect("queued")["run"]["id"]
            .as_str()
            .expect("run id")
            .to_owned();
        let mixed = [
            Task {
                source: Source::Routine { id: routine_id, run: run_id },
                order: 0,
                ..Task::waiting("R", "", None, None, 0)
            },
            Task { kind: Kind::Plan, source: Source::User, order: 1, ..Task::waiting("P0", "x", None, None, 0) },
        ];
        hub.store
            .kv_set(&format!("{}b-auto", tasks::PREFIX), &serde_json::to_string(&mixed).expect("json"))
            .expect("saved");
        let kept = tasks::change(&hub, "b-auto", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(kept.start.len(), 2, "P3 routine and P0 plan both start with auto throttling off");

        // Without CODYNC_MAX_CONCURRENCY, default 16 admits >8 concurrent tasks when folders do not contend.
        drop(env);
        let _unset = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, None);
        let subs: Vec<_> = (0..12).map(|i| dir.join(format!("s{i}"))).collect();
        for s in &subs {
            std::fs::create_dir_all(s).expect("mkdir sub");
        }
        let wide_box: Vec<Task> =
            subs.iter().enumerate().map(|(i, p)| with_dir(&format!("w{i}"), p, i64::try_from(i).unwrap())).collect();
        hub.store
            .kv_set(&format!("{}b-auto", tasks::PREFIX), &serde_json::to_string(&wide_box).expect("json"))
            .expect("saved");
        let wide_plan = tasks::change(&hub, "b-auto", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(wide_plan.start.len(), 12, "max_threads=None opens directly up to default 16");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_plan_skips_same_folder_duplicates_without_blocking_other_folders_or_worktrees() {
        let dir = std::env::temp_dir().join(format!("codync-dispatch-dedup-{}", uuid::Uuid::new_v4()));
        let dir_a = dir.join("a");
        let dir_b = dir.join("b");
        std::fs::create_dir_all(&dir_a).expect("mkdir a");
        std::fs::create_dir_all(&dir_b).expect("mkdir b");
        let hub = hub();
        let with_dir = |title: &str, folder: &std::path::Path, order: i64| Task {
            setup: Setup { cwd: Some(folder.to_string_lossy().into_owned()), ..Setup::default() },
            order,
            ..Task::waiting(title, "x", None, None, 0)
        };

        // 1. max_threads = None: [A1, A2, B1] starts [A1, B1] and leaves A2 Waiting without head-of-line blocking.
        let cfg_auto = BotConfig { max_threads: None, ..bot("b-dedup", "Dedup", dir_a.to_str().unwrap()) };
        hub.store.save_bot(&cfg_auto).expect("saved");
        let box_auto = [with_dir("A1", &dir_a, 0), with_dir("A2", &dir_a, 1), with_dir("B1", &dir_b, 2)];
        hub.store
            .kv_set(&format!("{}b-dedup", tasks::PREFIX), &serde_json::to_string(&box_auto).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-dedup", |tasks| plan(&hub, &cfg_auto, tasks, None)).expect("planned");
        let started: Vec<&str> = planned.start.iter().map(|(_, t)| t.title.as_str()).collect();
        assert_eq!(started, ["A1", "B1"]);
        let remaining = tasks::load(&hub.store, "b-dedup");
        assert_eq!(
            remaining.iter().find(|t| t.title == "A2").map(|t| t.status),
            Some(Status::Waiting),
            "second same-folder task stays Waiting"
        );
        assert!(hub.concurrency.has_waiting_bots(), "deferred same-folder task registers bot for wakeup");

        // 2. Legacy positive max_threads: Some(2): A2's skipped seat passes cleanly to B1.
        let cfg_legacy = BotConfig { max_threads: Some(2), ..cfg_auto.clone() };
        hub.store.save_bot(&cfg_legacy).expect("saved");
        hub.store
            .kv_set(&format!("{}b-dedup", tasks::PREFIX), &serde_json::to_string(&box_auto).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-dedup", |tasks| plan(&hub, &cfg_legacy, tasks, None)).expect("planned");
        let started: Vec<&str> = planned.start.iter().map(|(_, t)| t.title.as_str()).collect();
        assert_eq!(started, ["A1", "B1"]);

        // 3. Live folder lease on dir_a under max_threads: Some(1) skips A1 and admits B1.
        let lease_a = hub
            .concurrency
            .try_acquire(
                crate::concurrency::Priority::P1Interactive,
                &crate::concurrency::WorkIsolation::SharedFolder(dir_a.clone()),
            )
            .expect("lease dir_a");
        let cfg_one = BotConfig { max_threads: Some(1), ..cfg_auto.clone() };
        hub.store.save_bot(&cfg_one).expect("saved");
        let box_lease = [with_dir("A1", &dir_a, 0), with_dir("B1", &dir_b, 1)];
        hub.store
            .kv_set(&format!("{}b-dedup", tasks::PREFIX), &serde_json::to_string(&box_lease).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-dedup", |tasks| plan(&hub, &cfg_one, tasks, None)).expect("planned");
        let started: Vec<&str> = planned.start.iter().map(|(_, t)| t.title.as_str()).collect();
        assert_eq!(started, ["B1"], "live folder lease on dir_a must not block dir_b");
        drop(lease_a);

        // 4. Plan task (ReadOnlyOrChat) in dir_a starts alongside writable A1 without conflicting on dir_a.
        let box_plan = [
            with_dir("A1", &dir_a, 0),
            with_dir("A2", &dir_a, 1),
            Task { kind: Kind::Plan, ..with_dir("Plan1", &dir_a, 2) },
        ];
        hub.store
            .kv_set(&format!("{}b-dedup", tasks::PREFIX), &serde_json::to_string(&box_plan).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-dedup", |tasks| plan(&hub, &cfg_legacy, tasks, None)).expect("planned");
        let started: Vec<&str> = planned.start.iter().map(|(_, t)| t.title.as_str()).collect();
        assert_eq!(started, ["A1", "Plan1"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_threads_some_zero_behaves_like_none_auto_managed() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("2"));

        let dir = std::env::temp_dir().join(format!("codync-dispatch-zero-{}", uuid::Uuid::new_v4()));
        let subs: Vec<_> = (0..3).map(|i| dir.join(format!("d{i}"))).collect();
        for s in &subs {
            std::fs::create_dir_all(s).expect("mkdir");
        }
        let hub = hub();
        hub.concurrency.set_honor_env_overrides(true);
        let cfg = BotConfig { max_threads: Some(0), ..bot("b-zero", "Zero", dir.to_str().unwrap()) };
        hub.store.save_bot(&cfg).expect("saved");

        assert_eq!(capacity_in_pool(&hub, &cfg, &[], None, true).free, usize::MAX);
        assert_eq!(tasks::over_ceiling(2, Some(0)), None);

        let box_: Vec<Task> = subs
            .iter()
            .enumerate()
            .map(|(i, p)| Task {
                setup: Setup { cwd: Some(p.to_string_lossy().into_owned()), ..Setup::default() },
                order: i64::try_from(i).unwrap(),
                ..Task::waiting(&format!("t{i}"), "x", None, None, 0)
            })
            .collect();
        hub.store
            .kv_set(&format!("{}b-zero", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-zero", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned.start.len(), 2, "Some(0) must map to global auto budget (2) just like None");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_max_concurrency_caps_legacy_positive_max_threads_in_plan() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("2"));

        let dir = std::env::temp_dir().join(format!("codync-dispatch-envcap-{}", uuid::Uuid::new_v4()));
        let subs: Vec<_> = (0..4).map(|i| dir.join(format!("d{i}"))).collect();
        for s in &subs {
            std::fs::create_dir_all(s).expect("mkdir");
        }
        let hub = hub();
        hub.concurrency.set_honor_env_overrides(true);
        let cfg = BotConfig { max_threads: Some(5), ..bot("b-cap", "Cap", dir.to_str().unwrap()) };
        hub.store.save_bot(&cfg).expect("saved");

        let box_: Vec<Task> = subs
            .iter()
            .enumerate()
            .map(|(i, p)| Task {
                setup: Setup { cwd: Some(p.to_string_lossy().into_owned()), ..Setup::default() },
                order: i64::try_from(i).unwrap(),
                ..Task::waiting(&format!("t{i}"), "x", None, None, 0)
            })
            .collect();
        hub.store
            .kv_set(&format!("{}b-cap", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-cap", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned.start.len(), 2, "CODYNC_MAX_CONCURRENCY=2 must cap legacy maxThreads=5");
        assert_eq!(tasks::load(&hub.store, "b-cap").iter().filter(|t| t.status == Status::Waiting).count(), 2);

        let _env_one = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("1"));
        hub.store
            .kv_set(&format!("{}b-cap", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("saved");
        let planned_one = tasks::change(&hub, "b-cap", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned_one.start.len(), 1, "CODYNC_MAX_CONCURRENCY=1 must cap legacy maxThreads=5 to 1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recovery_watcher_wakes_deferred_waiting_bots_after_folder_lease_release() {
        struct FixedProbe;
        impl crate::concurrency::probe::SystemProbe for FixedProbe {
            fn sample(&self) -> crate::concurrency::probe::SystemSnapshot {
                crate::concurrency::probe::SystemSnapshot {
                    logical_cpus: 4,
                    total_ram_bytes: 16 * crate::concurrency::GIB,
                    ..Default::default()
                }
            }
        }

        let dir = std::env::temp_dir().join(format!("codync-recovery-watch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let gov = crate::concurrency::Governor::with_probe(
            Arc::new(FixedProbe),
            crate::concurrency::GovernorConfig {
                probe_ttl: std::time::Duration::ZERO,
                backpressure_window: std::time::Duration::from_millis(60),
                backpressure_cooldown: std::time::Duration::from_millis(60),
                wait_recheck_interval: std::time::Duration::from_millis(20),
                honor_env_overrides: false,
            },
        );
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("open store");
        let identity = crate::remote::identity::Identity::load_or_create(&dir).expect("identity");
        let hub = Hub::with_test_governor(store, "test-host".into(), identity, "token".into(), 0, gov);

        let cfg = BotConfig { max_threads: None, ..bot("b-watch", "Watch", dir.to_str().unwrap()) };
        hub.store.save_bot(&cfg).expect("saved");

        // Hold SharedFolder(dir) so the bot's task stays deferred until the lease drops.
        let lease = hub
            .concurrency
            .try_acquire(
                crate::concurrency::Priority::P1Interactive,
                &crate::concurrency::WorkIsolation::SharedFolder(dir.clone()),
            )
            .expect("acquire shared folder lease");

        let routine =
            json!({"name": "WatchJob", "instruction": "x", "triggers": [{"type": "interval", "seconds": 1800}]});
        let routine_id = hub.routines.save(&hub, "b-watch", &routine).expect("saved")["routine"]["id"]
            .as_str()
            .expect("routine id")
            .to_owned();
        let run_id = hub
            .routines
            .enqueue(&hub.store, "b-watch", &routine_id, json!({}), Some("d0".into()), false)
            .expect("queued")["run"]["id"]
            .as_str()
            .expect("run id")
            .to_owned();
        let task = Task {
            source: Source::Routine { id: routine_id, run: run_id },
            order: 0,
            ..Task::waiting("WatchJob", "", None, None, 0)
        };
        hub.store
            .kv_set(&format!("{}b-watch", tasks::PREFIX), &serde_json::to_string(&[task]).expect("json"))
            .expect("saved");

        dispatch(&hub, "b-watch");
        assert_eq!(tasks::load(&hub.store, "b-watch")[0].status, Status::Waiting, "deferred by SharedFolder lease");
        assert!(hub.concurrency.has_waiting_bots());
        assert_eq!(hub.concurrency.status().active_count, 1);

        crate::chat::work::start_recovery_watcher_with_interval(&hub, std::time::Duration::from_millis(20));
        drop(lease);

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while tasks::load(&hub.store, "b-watch").first().is_some_and(|t| t.status == Status::Waiting) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("recovery watcher must wake deferred routine after folder lease drops");

        assert_eq!(tasks::load(&hub.store, "b-watch")[0].status, Status::Working);
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn shared_folder_wait_is_reported_and_cross_bot_release_wakes_immediately() {
        let hub = hub();
        let dir = std::env::temp_dir().join(format!("codync-folder-wait-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = BotConfig { max_threads: None, ..bot("folder-wait", "Wait", "/tmp") };
        hub.store.save_bot(&cfg).unwrap();
        let lease = hub
            .concurrency
            .try_acquire(
                crate::concurrency::Priority::P1Interactive,
                &crate::concurrency::WorkIsolation::SharedFolder(dir.clone()),
            )
            .unwrap();
        let task = Task {
            setup: Setup { cwd: Some(dir.to_string_lossy().into_owned()), ..Setup::default() },
            ..task("waiting-folder", Status::Waiting, 0)
        };
        hub.store.kv_set("work.folder-wait", &serde_json::to_string(&[task]).unwrap()).unwrap();
        dispatch(&hub, &cfg.id);
        assert_eq!(tasks::wire(&hub, &cfg)[0]["wait"]["kind"], "folder");
        assert!(tasks::lines(&hub, &cfg, "Your").unwrap().contains("release its shared folder"));
        let note = super::super::steer::still_waits(&hub, &cfg.id, "waiting-folder").unwrap();
        assert!(note.contains("release its shared folder"));
        assert!(!note.contains("this turn"));
        assert!(hub.concurrency.has_waiting_bots());
        drop(lease);
        super::super::wake_waiting_bots(&hub);
        assert_eq!(tasks::load(&hub.store, &cfg.id)[0].status, Status::Working);
        hub.shutdown().await;
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn own_folder_and_workflow_folder_run_multiple_tasks_concurrently_without_shared_folder_lock() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("4"));

        let hub = hub();
        let bot_id = format!("b-own-{}", uuid::Uuid::new_v4());
        let own_dir = crate::agent::workspace::path(&bot_id);
        std::fs::create_dir_all(&own_dir).expect("mkdir own workspace");
        let own_str = own_dir.to_string_lossy().into_owned();
        let cfg = BotConfig { max_threads: None, ..bot(&bot_id, "OwnConc", &own_str) };
        hub.store.save_bot(&cfg).expect("save owner");

        let with_source = |title: &str, order: i64, source: Source, cwd: Option<&str>| -> Task {
            let mut t = task(title, Status::Waiting, order);
            t.source = source;
            t.setup.cwd = cwd.map(str::to_owned);
            t
        };

        let t1 = with_source("T1", 0, Source::Bot, None);
        let t2 = with_source("T2", 1, Source::Bot, Some(&own_str));
        let t3 = with_source("T3", 2, Source::User, Some(&own_str));
        assert!(
            matches!(
                task_isolation_for_plan(&hub, &cfg, &t1, None, None, &[], false),
                crate::concurrency::WorkIsolation::ReadOnlyOrChat
            ),
            "bot own_folder task must be exempt from SharedFolder lock"
        );
        let own_slash = format!("{own_str}/");
        let t1_slash = with_source("T1-slash", 0, Source::Bot, Some(&own_slash));
        assert!(
            matches!(
                task_isolation_for_plan(&hub, &cfg, &t1_slash, None, None, &[], false),
                crate::concurrency::WorkIsolation::ReadOnlyOrChat
            ),
            "trailing-slash own_folder task must remain exempt from SharedFolder lock"
        );

        let wf_id = format!("wf-{}", uuid::Uuid::new_v4());
        let wf_dir = crate::agent::workspace::workflow_path(&wf_id);
        std::fs::create_dir_all(&wf_dir).expect("mkdir workflow workspace");
        let wf_str = wf_dir.to_string_lossy().into_owned();
        let t_wf = with_source("WF1", 3, Source::Bot, Some(&wf_str));
        assert!(
            matches!(
                task_isolation_for_plan(&hub, &cfg, &t_wf, None, None, &[], false),
                crate::concurrency::WorkIsolation::ReadOnlyOrChat
            ),
            "workflow workspace task must be exempt from SharedFolder lock"
        );
        let wf_slash = format!("{wf_str}/");
        let t_wf_slash = with_source("WF1-slash", 4, Source::Bot, Some(&wf_slash));
        assert!(
            matches!(
                task_isolation_for_plan(&hub, &cfg, &t_wf_slash, None, None, &[], false),
                crate::concurrency::WorkIsolation::ReadOnlyOrChat
            ),
            "trailing-slash workflow workspace task must remain exempt from SharedFolder lock"
        );

        let box_ = [t1, t2, t3];
        hub.store
            .kv_set(&format!("{}{bot_id}", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("save box");

        // Even while a foreground ReadOnlyOrChat turn holds a slot, all 3 own_folder tasks plan concurrently.
        let _fg = hub
            .concurrency
            .try_acquire(crate::concurrency::Priority::P0Foreground, &crate::concurrency::WorkIsolation::ReadOnlyOrChat)
            .expect("fg permit");
        let planned = tasks::change(&hub, &bot_id, |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        let started: Vec<&str> = planned.start.iter().map(|(_, t)| t.title.as_str()).collect();
        assert_eq!(started, ["T1", "T2", "T3"], "own_folder tasks must not serialize on SharedFolder");
        assert!(
            planned.start.iter().all(|(thread, _)| thread.cwd == own_str),
            "all own_folder tasks stay in own_folder"
        );

        let plain_cfg = BotConfig { plain: true, ..bot("b-plain", "Plain", "/tmp") };
        let plain_task_id = uuid::Uuid::new_v4().to_string();
        let plain_dir = super::super::plain::own_folder(&plain_task_id).expect("plain own folder");
        let plain_str = plain_dir.to_string_lossy().into_owned();
        let mut t_plain = with_source("Plain1", 5, Source::User, Some(&plain_str));
        t_plain.id = plain_task_id;
        assert!(
            matches!(
                task_isolation_for_plan(&hub, &plain_cfg, &t_plain, None, None, &[], false),
                crate::concurrency::WorkIsolation::ReadOnlyOrChat
            ),
            "plain thread own_folder task must be exempt from SharedFolder lock"
        );
        let _ = std::fs::remove_dir_all(&plain_dir);

        let _ = std::fs::remove_dir_all(own_dir.parent().unwrap_or(&own_dir));
        let _ = std::fs::remove_dir_all(&wf_dir);
    }

    #[test]
    fn external_folder_retains_shared_folder_serialization_even_when_owner_has_projects() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("4"));

        let hub = hub();
        let ext_dir = std::env::temp_dir().join(format!("codync-dispatch-ext-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        let ext_str = ext_dir.to_string_lossy().into_owned();

        // Owner whose own workspace is an external folder (not bots/<id>/workspace).
        let cfg_ext = BotConfig { max_threads: None, ..bot("b-ext", "ExtBot", &ext_str) };
        hub.store.save_bot(&cfg_ext).expect("save ext bot");
        let e1 =
            Task { setup: Setup { cwd: Some(ext_str.clone()), ..Setup::default() }, ..task("E1", Status::Waiting, 0) };
        let e2 =
            Task { setup: Setup { cwd: Some(ext_str.clone()), ..Setup::default() }, ..task("E2", Status::Waiting, 1) };
        hub.store
            .kv_set(&format!("{}b-ext", tasks::PREFIX), &serde_json::to_string(&[e1, e2]).expect("json"))
            .expect("save box");
        let planned = tasks::change(&hub, "b-ext", |tasks| plan(&hub, &cfg_ext, tasks, None)).expect("planned");
        let started: Vec<&str> = planned.start.iter().map(|(_, t)| t.title.as_str()).collect();
        assert_eq!(started, ["E1"], "external SharedFolder tasks still serialize");
        assert_eq!(
            tasks::load(&hub.store, "b-ext").iter().find(|t| t.title == "E2").map(|t| t.status),
            Some(Status::Waiting)
        );

        // Owner in own_folder with an external project still gets SharedFolder when running non-worktree in ext_dir.
        let own_bot_id = format!("b-ownproj-{}", uuid::Uuid::new_v4());
        let own_dir = crate::agent::workspace::path(&own_bot_id);
        std::fs::create_dir_all(&own_dir).expect("mkdir own");
        let cfg_own = BotConfig {
            projects: vec![ext_str.clone()],
            ..bot(&own_bot_id, "OwnWithProj", &own_dir.to_string_lossy())
        };
        let t_proj = Task { setup: Setup { cwd: Some(ext_str), ..Setup::default() }, ..task("P1", Status::Waiting, 0) };
        let iso = task_isolation_for_plan(&hub, &cfg_own, &t_proj, None, None, &[], false);
        assert!(
            matches!(iso, crate::concurrency::WorkIsolation::SharedFolder(ref p) if p == &ext_dir),
            "task in external project directory must keep SharedFolder protection: {iso:?}"
        );

        let _ = std::fs::remove_dir_all(&ext_dir);
        let _ = std::fs::remove_dir_all(own_dir.parent().unwrap_or(&own_dir));
    }

    #[test]
    fn high_max_threads_caps_plan_at_global_16_budget_and_defers_remaining() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _g1 = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, None);
        let _g2 = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GROUP_MAX, None);

        let dir = std::env::temp_dir().join(format!("codync-dispatch-cap16-{}", uuid::Uuid::new_v4()));
        let subs: Vec<_> = (0..20).map(|i| dir.join(format!("d{i}"))).collect();
        for s in &subs {
            std::fs::create_dir_all(s).expect("mkdir");
        }
        let hub = hub();
        hub.concurrency.set_honor_env_overrides(true);
        let cfg = BotConfig { max_threads: Some(20), ..bot("b-cap16", "Cap16", dir.to_str().expect("dir str")) };
        hub.store.save_bot(&cfg).expect("saved");

        let box_: Vec<Task> = subs
            .iter()
            .enumerate()
            .map(|(i, p)| Task {
                setup: Setup { cwd: Some(p.to_string_lossy().into_owned()), ..Setup::default() },
                order: i64::try_from(i).expect("index fits i64"),
                ..Task::waiting(&format!("t{i}"), "x", None, None, 0)
            })
            .collect();
        hub.store
            .kv_set(&format!("{}b-cap16", tasks::PREFIX), &serde_json::to_string(&box_).expect("json"))
            .expect("saved");
        let planned = tasks::change(&hub, "b-cap16", |tasks| plan(&hub, &cfg, tasks, None)).expect("planned");
        assert_eq!(planned.start.len(), 16, "maxThreads=20 must be capped by global budget 16 in plan");
        assert_eq!(tasks::load(&hub.store, "b-cap16").iter().filter(|t| t.status == Status::Waiting).count(), 4);
        assert!(hub.concurrency.has_waiting_bots(), "deferred waiting tasks must register bot for wake");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
