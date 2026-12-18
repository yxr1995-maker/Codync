//! Workflows: a graph on this computer, its runs, and the steps that call bots.

mod agent;
mod graph;
mod hooks;
mod limits;
mod model;
pub use model::RunStatus;
mod outline;
mod run;
mod schedule;
mod script;
mod script_child;
mod script_run;
mod service;
mod source;
mod store;
mod tools;
mod walk;

pub use agent::{begin as agent_begin, mark_started as agent_mark_started, session_slot};
pub use graph::{BotState, validate};
pub use hooks::receive as receive_hook;
pub use model::{Edge, Graph, Node, NodeKind, Point, PortType, TriggerKind, default_graph, field_str, new_id};
pub use outline::{EditMode, Outline, edit_mode, graph_from_outline, outline_of, reading_order, step_ranks};
pub use run::{RunContext, retry_one as retry_step};
#[cfg(test)]
pub(crate) use script::draws as script_draws;
pub(crate) use script::generate as generate_script;
pub use script_child::{ARG as SCRIPT_WORKER_ARG, worker as script_worker};
#[cfg(test)]
pub use service::start_run;
pub use service::{Workflows, clear_bot, restore, start, start_run_with_context};
pub use source::{SourceTarget, source_choices, source_target, with_source};
pub use store::{exists, published_hooks};
pub use tools::{INSTRUCTIONS, call as tool_call, parse_run_args, tools as tool_list};
