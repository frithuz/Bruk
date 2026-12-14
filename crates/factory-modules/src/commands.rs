//! Commands (`command`) and the window chrome that runs them (`menu.item`, `toolbar.item`,
//! `statusbar.item`): what the modules that are on contribute, and running their commands.
//!
//! The chrome is data in each module's manifest, checked when the manifest is
//! ([`ModuleManifest::validate`](factory_module_api::ModuleManifest::validate)); the module
//! returns a command handler exactly when it lists commands, checked when it is turned on. A
//! command runs while its module counts as busy, so the module can't be turned off under it,
//! with secrets removed from what it says and from its error, and is cancelled when Bruk quits.

use std::sync::Arc;

use factory_module_api::{
    CancelToken, ModuleId,
    commands::{
        CommandContribution, CommandHandler, CommandOutcome, CommandRequest, MenuItemContribution,
        StatusBarItemContribution, ToolbarItemContribution, command_ref,
    },
    views::ViewContribution,
};

use crate::{
    HostError, ModuleHost,
    host::{Busy, ModuleEntry},
    lock,
};

/// What a module that is on adds to Bruk's window: its commands, and the menu items, toolbar
/// items and status bar items that run them, as its manifest lists them.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleChrome {
    pub module_id: ModuleId,
    /// The module's name, for its badge and tooltips.
    pub module_name: String,
    pub commands: Vec<CommandContribution>,
    pub menu_items: Vec<MenuItemContribution>,
    pub toolbar_items: Vec<ToolbarItemContribution>,
    pub statusbar_items: Vec<StatusBarItemContribution>,
    /// The module's views, which its status bar items may open.
    pub views: Vec<ViewContribution>,
}

impl ModuleChrome {
    fn of(entry: &ModuleEntry) -> Self {
        let contributions = &entry.manifest.contributions;
        Self {
            module_id: entry.manifest.id.clone(),
            module_name: entry.manifest.name.clone(),
            commands: contributions.commands.clone(),
            menu_items: contributions.menu_items.clone(),
            toolbar_items: contributions.toolbar_items.clone(),
            statusbar_items: contributions.statusbar_items.clone(),
            views: contributions.views.clone(),
        }
    }

    /// The view `id` of this module.
    pub fn view(&self, id: &str) -> Option<&ViewContribution> {
        self.views.iter().find(|view| view.id.as_str() == id)
    }

    /// The command `id` of this module.
    pub fn command(&self, id: &str) -> Option<&CommandContribution> {
        self.commands
            .iter()
            .find(|command| command.id.as_str() == id)
    }
}

struct PendingCommand {
    entry: Arc<ModuleEntry>,
    handler: Arc<dyn CommandHandler>,
    request: CommandRequest,
    _busy: Busy,
}

impl ModuleHost {
    /// The commands, menu items, toolbar items and status bar items of the modules that are on, in
    /// load order. Modules that contribute none are left out; one turned on or off changes what
    /// this returns.
    pub fn chrome(&self) -> Vec<ModuleChrome> {
        self.entries()
            .iter()
            .filter(|entry| entry.manifest.contributions.has_chrome() && entry.is_on())
            .map(|entry| ModuleChrome::of(entry))
            .collect()
    }

    /// Runs one of a module's commands for people who chose it (the palette, its shortcut, or a
    /// menu, toolbar or status bar item). Blocks; call it from a worker thread.
    ///
    /// The command has to be one the module lists, and the module has to be on. It runs while
    /// the module counts as busy, and `cancel` fires when Bruk quits. What it says, and its error,
    /// come back with every live secret removed.
    pub fn run_command(
        &self,
        module: &str,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, HostError> {
        self.dispatch_command(self.bind_command(module, request)?, cancel)
    }

    /// Reserve the current handler at click time. Until the worker finishes
    /// or drops the job, replacement cannot redirect a queued command to
    /// another executable with the same ID. No module code runs here.
    pub fn prepare_command(
        self: &Arc<Self>,
        module: &str,
        request: CommandRequest,
    ) -> Result<impl FnOnce() -> Result<CommandOutcome, HostError> + Send + 'static, HostError>
    {
        let pending = self.bind_command(module, request)?;
        let host = self.clone();
        Ok(move || host.dispatch_command(pending, &CancelToken::new()))
    }

    fn bind_command(
        &self,
        module: &str,
        request: CommandRequest,
    ) -> Result<PendingCommand, HostError> {
        let entry = self.entry(module)?;
        let reference = command_ref(&entry.manifest.id, &request.command);
        if entry
            .manifest
            .contributions
            .command(request.command.as_str())
            .is_none()
        {
            return Err(HostError::UnknownCommand(reference));
        }
        let (handler, _busy) = {
            let running = lock(&entry.running);
            let Some(running) = running.as_ref() else {
                return Err(HostError::ModuleOff {
                    module: entry.manifest.name.clone(),
                });
            };
            let Some(handler) = running.commands.clone() else {
                return Err(HostError::UnknownCommand(reference));
            };
            // Counted while the module is known to be on, so turning it off sees it.
            (handler, Busy::new(&entry.activity))
        };
        Ok(PendingCommand {
            entry,
            handler,
            request,
            _busy,
        })
    }

    fn dispatch_command(
        &self,
        pending: PendingCommand,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, HostError> {
        let PendingCommand {
            entry,
            handler,
            request,
            _busy,
        } = pending;
        let reference = command_ref(&entry.manifest.id, &request.command);
        let _quit = self.quit.on_cancel({
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        if cancel.is_cancelled() {
            return Err(factory_module_api::ModuleError::Cancelled.into());
        }
        log::info!(
            target: "bruk::modules",
            "command.started command={reference} source={:?} view={}",
            request.source,
            request.context.view.as_str()
        );
        let outcome = self.call("running a command", || {
            let ctx = entry
                .ctx
                .for_project(request.context.project.as_ref().map(|p| p.id));
            handler.run_command(&ctx, request, cancel)
        });
        match outcome {
            Ok(outcome) => {
                log::info!(target: "bruk::modules", "command.finished command={reference}");
                Ok(self.shared.redactors.redact_value(outcome))
            }
            Err(err) => {
                log::warn!(target: "bruk::modules", "command.failed command={reference} error={err}");
                Err(err)
            }
        }
    }
}
