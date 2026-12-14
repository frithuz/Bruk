//! Runtime intervals in Instruments. Separate signpost IDs let concurrent steps overlap.

#[cfg(target_os = "macos")]
use crate::system_log;
use crate::system_log::Category;

/// Names must be literals at the signpost call site. Keep in sync with macos_os_log.c.
#[repr(u8)]
#[derive(Clone, Copy)]
enum Kind {
    Run = 1,
    Step,
    ChatTurn,
    AgentStart,
}

/// Ends the interval on drop, including on error, cancellation or unwind.
#[must_use]
pub struct Interval {
    #[cfg(target_os = "macos")]
    active: Option<(&'static system_log::macos::OsLogHandle, Kind, u64)>,
}

impl Interval {
    pub fn run(run_id: &str) -> Self {
        Self::begin(
            Category::Workflow,
            Kind::Run,
            format_args!("run_id={run_id}"),
        )
    }

    pub fn step(run_id: &str, step_index: usize) -> Self {
        Self::begin(
            Category::Workflow,
            Kind::Step,
            format_args!("run_id={run_id} step_index={step_index}"),
        )
    }

    pub fn chat_turn(chat_id: &str) -> Self {
        Self::begin(
            Category::Chat,
            Kind::ChatTurn,
            format_args!("chat_id={chat_id}"),
        )
    }

    pub fn agent_start(module: &str) -> Self {
        Self::begin(
            Category::Modules,
            Kind::AgentStart,
            format_args!("module={module}"),
        )
    }

    fn begin(category: Category, kind: Kind, detail: std::fmt::Arguments<'_>) -> Self {
        #[cfg(target_os = "macos")]
        {
            let active = system_log::handle(category).map(|handle| {
                let id = handle.interval_begin(kind as u8, &detail.to_string());
                (handle, kind, id)
            });
            Self { active }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (category, kind, detail);
            Self {}
        }
    }
}

impl Drop for Interval {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some((handle, kind, id)) = self.active {
            handle.interval_end(kind as u8, id);
        }
    }
}
