//! The It's a Plan issue source: one project's issues, with its settings under Project Settings ›
//! Issues & intake.

use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use factory_module_api::{
    CancelToken, IssueSourceId, ModuleContext, ModuleError,
    issues::{
        Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
        IssueSourceDescriptor, IssueSourceProvider, TrackerState, WorkKind, WorkTarget,
        effective_clauses,
    },
    services::LogLevel,
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, Notice, NoticeTone, SelectChoice,
        SettingsMap, SettingsSchema, SettingsSection,
    },
};
use serde_json::json;

use crate::{
    AGENT_WORKING_LABEL, DEFAULT_COMPLETED_DAYS, LOG_TARGET, MAX_COMPLETED_DAYS, SOURCE_ID,
    api::{self, ApiError, Client, Pause, sentence},
    changes::{Changes, Comment, LabelChange},
    check::{self, Account, ProjectAccess},
    config::{self, Resolved, Unready, check_project_ref},
    filters,
    pane::API_KEY_HELP,
    project::Column,
    projects::{self, Listed},
    settings,
    sync::{DetailsCache, Sync},
    time::{self, Clock},
    trust::{self, Trust, Trusted},
};

/// Where the pane is, as a project's page names it.
const PANE: &str = "Settings › Modules › It's a Plan";

/// What the source calls the authors it trusts, as Bruk's switch and Unmatched name them.
const TRUSTED_AUTHORS: &str = "trusted authors";

/// What Bruk says under its switch: where people choose who counts.
const TRUSTED_AUTHORS_NOTE: &str = "Who counts is chosen under Trusted authors above. Issues from anyone else wait in Unmatched, where you can still queue them yourself.";

/// The issue details read so far, per server, fingerprint of the API key and project: another key
/// may not see the same.
type DetailsCaches = HashMap<(String, u64, String), DetailsCache>;

/// How long the projects read for a project's page are used again when the page is read again,
/// so saving one change after another asks It's a Plan once.
const LISTING_REUSE_SECS: i64 = 30;

/// How long lookups go on using the project and trusted members read last, so a run of them reads
/// each issue and nothing else. A lookup that asks for fresh access reads them again.
const ACCESS_REUSE_SECS: i64 = 30;

/// What reading projects gave, for the lookups that follow. Reads can overlap, so what one gives
/// is kept only while nothing newer is known.
#[derive(Default)]
struct KeptAccesses {
    /// How many reads have begun.
    begun: u64,
    projects: HashMap<AccessKey, KeptProject>,
}

#[derive(Default)]
struct KeptProject {
    /// The last read this knows the outcome of. What it or an earlier one gives isn't kept again.
    settled: u64,
    access: Option<KeptAccess>,
}

impl KeptAccesses {
    /// Begins a read of a project, dropping what was kept of it.
    fn begin(&mut self, key: &AccessKey, now: i64) -> AccessRead {
        if let Some(project) = self.projects.get_mut(key) {
            project.access = None;
        }
        self.begun += 1;
        AccessRead {
            number: self.begun,
            at: now,
        }
    }

    fn get(&self, key: &AccessKey, now: i64) -> Option<KeptAccess> {
        let kept = self.projects.get(key)?.access.as_ref()?;
        kept.is_fresh(now).then(|| kept.clone())
    }

    fn keep(&mut self, key: &AccessKey, access: KeptAccess, now: i64) {
        for project in self.projects.values_mut() {
            project.access.take_if(|kept| !kept.is_fresh(now));
        }
        let project = self.projects.entry(key.clone()).or_default();
        if access.read.number > project.settled {
            project.settled = access.read.number;
            project.access = Some(access);
        }
    }

    /// Drops what was kept of a project It's a Plan refused or that couldn't be read. Reads still
    /// going on may have been answered before that, so what they give isn't kept either.
    fn forget(&mut self, key: &AccessKey) {
        let project = self.projects.entry(key.clone()).or_default();
        project.settled = self.begun;
        project.access = None;
    }
}

/// One read of a project.
#[derive(Debug, Clone, Copy)]
struct AccessRead {
    /// Its place among all reads, as several can begin in the same second.
    number: u64,
    /// When it began, by the source's clock.
    at: i64,
}

/// Everything that decides what reading a project gives: lookups share it only when all of it is
/// the same.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AccessKey {
    /// The server's address.
    server: String,
    /// What the API key held, as a fingerprint.
    fingerprint: u64,
    /// The project's `ref` or key, as set for the project.
    project: String,
    trust: Trust,
}

/// A project the key may work in, and whom it trusts.
#[derive(Debug, Clone)]
struct KeptAccess {
    read: AccessRead,
    access: ProjectAccess,
    trusted: Trusted,
}

impl KeptAccess {
    fn is_fresh(&self, now: i64) -> bool {
        (0..ACCESS_REUSE_SECS).contains(&(now - self.read.at))
    }
}

/// What each server and key gave for the Project pop-up, by the server's address and the key's
/// reference in Bruk's secrets.
type Listings = HashMap<(String, String), Listing>;

/// The projects a server and key gave for the Project pop-up, or why they gave none.
#[derive(Debug, Clone)]
struct Listing {
    /// When, by the source's clock.
    read_at: i64,
    /// What the key held, as a fingerprint, so a secret replaced in Settings › Secrets is read
    /// with again.
    fingerprint: u64,
    projects: Result<Vec<Listed>, String>,
}

/// What the Project pop-up has to offer.
enum ProjectList {
    /// No server and key to list with yet.
    Unready(Unready),
    /// Not read with this server and key yet.
    Unread,
    /// The projects the key can work in, or why It's a Plan gave none, and which server and key
    /// it used and where each was set ([`Resolved::sources`]).
    Read {
        projects: Result<Vec<Listed>, String>,
        sources: String,
    },
}

/// It's a Plan: one project's issues.
pub struct ItsAPlanIssues {
    pause: Arc<Pause>,
    clock: Arc<Clock>,
    /// The details each key read of a project's issues, so a sync reads only those of issues that
    /// are new or changed. Kept in memory only.
    details: Mutex<DetailsCaches>,
    /// The projects each server and key gave for the Project pop-up, in memory only.
    listings: Mutex<Listings>,
    /// The projects read last, for lookups, in memory only.
    accesses: Mutex<KeptAccesses>,
    /// Fingerprints the keys the projects were read with, with a seed of its own.
    fingerprints: RandomState,
}

impl ItsAPlanIssues {
    pub fn new() -> Self {
        Self::with_parts(Arc::new(api::wait_out), Arc::new(time::now))
    }

    /// The source, waiting out rate limits with `pause` and telling the time with `clock` (tests
    /// pass their own).
    pub(crate) fn with_parts(pause: Arc<Pause>, clock: Arc<Clock>) -> Self {
        Self {
            pause,
            clock,
            details: Mutex::default(),
            listings: Mutex::default(),
            accesses: Mutex::default(),
            fingerprints: RandomState::new(),
        }
    }

    /// What every sync does before it lists: reads the project, and checks that the key can read
    /// and change its work items. Test & Sync (`testing`) first asks who the key acts as, which
    /// says whether the server is It's a Plan and accepts the key, and also notes whether the key
    /// can create the working label and, while the project trusts members of some roles only,
    /// checks that it can read the project's members. Every error says where the server and key
    /// came from. It always asks It's a Plan, so what was kept for lookups is dropped first.
    fn open(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        testing: bool,
        cancel: &CancelToken,
    ) -> Result<Opened, ModuleError> {
        let resolved = config::resolve(ctx, project)?;
        let access_key = self.access_key(&resolved, project);
        let read = self.accesses().begin(&access_key, (self.clock)());
        self.read_project(ctx, resolved, access_key.clone(), read, testing, cancel)
            .inspect_err(|_| self.accesses().forget(&access_key))
    }

    /// The requests and checks of [`Self::open`].
    fn read_project(
        &self,
        ctx: &ModuleContext,
        resolved: Resolved,
        access_key: AccessKey,
        read: AccessRead,
        testing: bool,
        cancel: &CancelToken,
    ) -> Result<Opened, ModuleError> {
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(&resolved.project);
        let sources = resolved.sources();
        let fail = |err: ModuleError| {
            if testing && !err.is_cancelled() {
                log_check(
                    ctx,
                    &resolved,
                    LogLevel::Warn,
                    "failed",
                    &format!("err={err}"),
                );
            }
            explained(err, &sources)
        };
        let from_api = |err: ApiError| fail(err.into_module_error());

        let account = if testing {
            Some(check::account(&client, cancel).map_err(from_api)?)
        } else {
            None
        };
        let access = check::project_access(&client, &resolved.project, cancel).map_err(from_api)?;
        if !access.can_read {
            return Err(fail(ModuleError::invalid_input(format!(
                "This API key can't read work items in {}.",
                access.project
            ))));
        }
        // Working on an issue means changing it (its label, comments and status), so a key that
        // can only read the project's work items can't take work from it.
        if !access.can_edit {
            return Err(fail(ModuleError::invalid_input(format!(
                "This API key can read issues in {} but can't change them. Bruk works only on issues it can comment on, label and move, so use a key whose owner can edit the project's work items.",
                access.project
            ))));
        }
        // Filtering trusted authors by role reads the project's members, which a sync would be
        // refused: say so now rather than at the list.
        let trust = &access_key.trust;
        if testing && trust.needs_roles() && !access.can_read_members {
            return Err(fail(ModuleError::invalid_input(trust::members_forbidden(
                &access.project,
            ))));
        }
        let mut notes = Vec::new();
        if !access.can_create_labels && !access.has_working_label {
            notes.push(format!(
                "This API key can't create labels in {}, so the {AGENT_WORKING_LABEL} label works only once the project has it.",
                access.project
            ));
        }
        if testing {
            log_check(
                ctx,
                &resolved,
                LogLevel::Info,
                "passed",
                &format!(
                    "server_from={} key_from={} completed_days={} completed_days_from={} trust={} notes={}",
                    resolved.server_from.name(),
                    resolved.key_from.name(),
                    resolved.completed_days,
                    resolved
                        .completed_days_from
                        .map_or("default", |from| from.name()),
                    trust.describe(),
                    notes.len()
                ),
            );
        }
        Ok(Opened {
            resolved,
            access,
            account,
            access_key,
            read,
            trusted: None,
            notes,
            sources,
        })
    }

    /// The project as a list or lookup read it less than [`ACCESS_REUSE_SECS`] ago with the same
    /// server, key, project and trust settings, for a lookup to use again.
    fn reopen(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Option<Opened>, ModuleError> {
        let resolved = config::resolve(ctx, project)?;
        let access_key = self.access_key(&resolved, project);
        let kept = self.accesses().get(&access_key, (self.clock)());
        Ok(kept.map(|kept| Opened {
            sources: resolved.sources(),
            resolved,
            access: kept.access,
            account: None,
            access_key,
            read: kept.read,
            trusted: Some(kept.trusted),
            notes: Vec::new(),
        }))
    }

    fn access_key(&self, resolved: &Resolved, project: &IssueProject) -> AccessKey {
        AccessKey {
            server: resolved.server.base().to_owned(),
            fingerprint: self.fingerprints.hash_one(resolved.key.expose().trim()),
            project: resolved.project.clone(),
            trust: Trust::from_settings(&project.settings),
        }
    }

    /// Who `opened`'s project trusts. What's read now is kept with the project for lookups.
    fn trusted(
        &self,
        client: &Client,
        opened: &Opened,
        cancel: &CancelToken,
    ) -> Result<Trusted, ApiError> {
        if let Some(trusted) = &opened.trusted {
            return Ok(trusted.clone());
        }
        let trust = opened.access_key.trust.clone();
        let trusted = Trusted::read(trust, client, &opened.access.project, cancel)
            .inspect_err(|_| self.accesses().forget(&opened.access_key))?;
        let kept = KeptAccess {
            read: opened.read,
            access: opened.access.clone(),
            trusted: trusted.clone(),
        };
        self.accesses()
            .keep(&opened.access_key, kept, (self.clock)());
        Ok(trusted)
    }

    /// A list and a direct lookup use the same project and author trust rules. When It's a Plan
    /// refuses the key, what was kept for lookups is dropped.
    fn with_sync<T>(
        &self,
        ctx: &ModuleContext,
        opened: &Opened,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
        read: impl FnOnce(&Sync<'_>) -> Result<T, ApiError>,
    ) -> Result<T, ModuleError> {
        let resolved = &opened.resolved;
        let project = opened.access.project.as_str();
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(project);
        let fail = |err: ApiError| {
            if err.is_refused() {
                self.accesses().forget(&opened.access_key);
            }
            explained(err.into_module_error(), &opened.sources)
        };
        let clauses = effective_clauses(filters);
        let me = if filters::uses_me(&clauses) {
            match &opened.account {
                Some(account) => account.id.clone(),
                None => check::account(&client, cancel).map_err(fail)?.id,
            }
        } else {
            None
        };
        let trusted = self.trusted(&client, opened, cancel).map_err(fail)?;

        read(&Sync {
            client: &client,
            project,
            setup: &opened.access.setup,
            clauses: &clauses,
            me: me.as_deref(),
            trusted: &trusted,
            completed_days: resolved.completed_days,
            now: (self.clock)(),
            cancel,
        })
        .map_err(fail)
    }

    /// Lists the project `opened` read: its open issues and those completed in the window that
    /// pass `filters`, reading only the details of issues new or changed since the last sync.
    fn sync(
        &self,
        ctx: &ModuleContext,
        opened: &Opened,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        self.with_sync(ctx, opened, filters, cancel, |sync| {
            // Taken out while the sync runs, so syncs of other projects don't wait on it.
            let key = (
                opened.access_key.server.clone(),
                opened.access_key.fingerprint,
                sync.project.to_owned(),
            );
            let mut cache = self.caches().remove(&key).unwrap_or_default();
            let synced = sync.run(&mut cache);
            self.caches().insert(key, cache);
            let synced = synced?;
            Ok(IssueList::new(sync.project, synced.issues)
                .with_server_filtered(true)
                .with_complete(synced.complete))
        })
    }

    /// Makes `change` to the project's issues, with the server and key it resolves to. It never
    /// uses what was kept for lookups, and drops it when It's a Plan refuses the key.
    fn change(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        cancel: &CancelToken,
        change: impl FnOnce(&Changes) -> Result<(), ModuleError>,
    ) -> Result<(), ModuleError> {
        let resolved = config::resolve(ctx, project)?;
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(&resolved.project);
        let sources = resolved.sources();
        let changed = change(&Changes {
            client: &client,
            project: &resolved.project,
            sources: &sources,
            cancel,
        });
        if client.was_refused() {
            self.accesses().forget(&self.access_key(&resolved, project));
        }
        changed
    }

    fn caches(&self) -> MutexGuard<'_, DetailsCaches> {
        self.details.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn accesses(&self) -> MutexGuard<'_, KeptAccesses> {
        self.accesses.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn listings(&self) -> MutexGuard<'_, Listings> {
        self.listings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the Project pop-up offers a project whose own settings are `values`, with the server
    /// and key it uses, its own or the pane's (`pane`). With `read`, the page is being drawn:
    /// It's a Plan is asked for the projects the key can work in, unless the same server and key
    /// gave them less than [`LISTING_REUSE_SECS`] ago. Without it, nothing is read, not even the
    /// key: what the server and key gave last is offered, as Bruk checks values with it.
    fn project_list(
        &self,
        ctx: &ModuleContext,
        values: &SettingsMap,
        pane: &SettingsMap,
        read: Option<&CancelToken>,
    ) -> Result<ProjectList, ModuleError> {
        let picked = match config::picked(values, pane) {
            Ok(picked) => picked,
            Err(unready) => return Ok(ProjectList::Unready(unready)),
        };
        let at = (picked.server.base().to_owned(), picked.reference.to_owned());
        let sources = picked.sources();
        let kept = self.listings().get(&at).cloned();
        let Some(cancel) = read else {
            return Ok(
                kept.map_or(ProjectList::Unread, |listing| ProjectList::Read {
                    projects: listing.projects,
                    sources,
                }),
            );
        };
        let connection = match config::connection(ctx, values, pane) {
            Ok(connection) => connection,
            Err(unready) => return Ok(ProjectList::Unready(unready)),
        };
        let fingerprint = self.fingerprints.hash_one(connection.key.expose().trim());
        let now = (self.clock)();
        if let Some(listing) = kept.filter(|listing| {
            listing.fingerprint == fingerprint
                && (0..LISTING_REUSE_SECS).contains(&(now - listing.read_at))
        }) {
            return Ok(ProjectList::Read {
                projects: listing.projects,
                sources,
            });
        }
        let client = Client::new(
            ctx,
            &connection.server,
            &connection.key,
            self.pause.as_ref(),
        );
        let projects = match projects::writable(&client, cancel) {
            Ok(listed) => {
                ctx.log().log(
                    LogLevel::Info,
                    LOG_TARGET,
                    &format!(
                        "itsaplan.projects.listed host={} server_from={} key_from={} writable={}",
                        connection.server.host(),
                        connection.server_from.name(),
                        connection.key_from.name(),
                        listed.len()
                    ),
                );
                Ok(listed)
            }
            Err(err) if err.is_cancelled() => return Err(ModuleError::Cancelled),
            Err(err) => Err(err.describe()),
        };
        self.listings().insert(
            at,
            Listing {
                read_at: now,
                fingerprint,
                projects: projects.clone(),
            },
        );
        Ok(ProjectList::Read { projects, sources })
    }

    /// The project's page: its server, API key, project and completed window, in the order
    /// they're filled in, and whose issues are trusted. The server, key and completed window have
    /// no default: Bruk fills a project's values in from the defaults, which would hide the
    /// pane's (`pane`). Each says what leaving it blank gives, from what the pane has saved now.
    /// The project is picked from `list`, or says what to set first; it isn't required, since a
    /// required field left blank would keep the server and key above it from being saved.
    fn page(pane: &SettingsMap, project: &IssueProject, list: ProjectList) -> SettingsSchema {
        let pane_server = config::text(pane, settings::SERVER);
        let server = Field::new(
            settings::SERVER,
            "Server",
            FieldKind::Text {
                placeholder: Some(pane_server.unwrap_or("https://plan.example.com").to_owned()),
                multiline: false,
            },
        )
        .with_description(match pane_server {
            Some(server) => format!("Blank uses {server}, from {PANE}."),
            None => format!(
                "The address of your It's a Plan. One is needed, here or under {PANE}, which has none yet."
            ),
        });

        let pane_key = config::text(pane, settings::API_KEY).is_some();
        let api_key = Field::new(
            settings::API_KEY,
            "API key",
            FieldKind::SecretPicker {
                placeholder: Some(
                    if pane_key {
                        "Blank uses the key from Settings › Modules"
                    } else {
                        "Choose an It's a Plan key"
                    }
                    .to_owned(),
                ),
            },
        )
        .with_description(if pane_key {
            format!("Blank uses the key picked under {PANE}. {API_KEY_HELP}")
        } else {
            format!(
                "One is needed, here or under {PANE}, which has none picked yet. {API_KEY_HELP}"
            )
        });

        let saved = config::text(&project.settings, settings::PROJECT);
        let (choices, description, problem) = project_choices(saved, list);
        let project_field = Field::new(settings::PROJECT, "Project", FieldKind::choice(choices))
            .with_description(description);

        let pane_days = config::completed_days(pane)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::from(DEFAULT_COMPLETED_DAYS));
        let completed_days = Field::new(
            settings::COMPLETED_DAYS,
            "Show completed issues for",
            FieldKind::integer(Some(0), Some(i64::from(MAX_COMPLETED_DAYS))),
        )
        .with_description(format!(
            "How many days an issue completed in It's a Plan stays in the Work Queue, shown as done, where 0 shows none. Blank uses {}, from {PANE}.",
            days(pane_days)
        ));

        let mut section = SettingsSection::new("project", "It's a Plan")
            .with_item(server)
            .with_item(api_key)
            .with_item(project_field);
        if let Some(problem) = problem {
            section = section.with_item(problem);
        }
        SettingsSchema::new()
            .with_section(section.with_item(completed_days))
            .with_section(trusted_authors_section())
    }
}

/// What the Project pop-up offers, `saved` being the project's `ref` or key saved so far: its
/// choices, what it says under its label, and why It's a Plan listed nothing, to show under it.
/// Whatever is saved stays one of the choices, listed or not, so it shows and stays saved.
fn project_choices(
    saved: Option<&str>,
    list: ProjectList,
) -> (Vec<SelectChoice>, String, Option<Notice>) {
    let saved_only = || {
        saved
            .map(|saved| SelectChoice::new(saved, saved))
            .into_iter()
            .collect::<Vec<_>>()
    };
    match list {
        ProjectList::Unready(Unready::Missing { server, key }) => {
            let first = match (server, key) {
                (true, true) => "Set the server and pick an API key",
                (true, false) => "Set the server",
                _ => "Pick an API key",
            };
            (
                saved_only(),
                format!(
                    "{first} first, here or under {PANE}: the projects the key can read and edit work items in are listed here."
                ),
                None,
            )
        }
        ProjectList::Unready(Unready::Invalid(err)) => (
            saved_only(),
            format!(
                "{} The projects the key can read and edit work items in are listed here once that's fixed.",
                sentence(&err.to_string())
            ),
            None,
        ),
        ProjectList::Unread => (saved_only(), PROJECT_HELP.to_owned(), None),
        ProjectList::Read {
            projects: Err(why),
            sources,
        } => (
            saved_only(),
            PROJECT_HELP.to_owned(),
            Some(Notice::new(
                PROJECT_LIST_NOTICE,
                NoticeTone::Warning,
                "Bruk couldn't list the It's a Plan projects",
                format!("{} {sources}", sentence(&why)),
            )),
        ),
        ProjectList::Read {
            projects: Ok(listed),
            ..
        } => {
            let description = match saved {
                _ if listed.is_empty() => format!(
                    "This API key can't read and edit work items in any It's a Plan project. Use a key whose owner can, here or under {PANE}."
                ),
                Some(saved) if !projects::lists(&listed, saved) => format!(
                    "{PROJECT_HELP} {saved}, saved before, isn't one of them: it stays picked until you pick another, and Test & Sync says what's wrong with it."
                ),
                _ => PROJECT_HELP.to_owned(),
            };
            (projects::choices(&listed, saved), description, None)
        }
    }
}

/// What the Project pop-up is for.
const PROJECT_HELP: &str = "The It's a Plan project whose issues become work, from those the API key can read and edit work items in.";

/// The id of the notice under the Project pop-up saying why It's a Plan listed no projects.
const PROJECT_LIST_NOTICE: &str = "project_list";

impl Default for ItsAPlanIssues {
    fn default() -> Self {
        Self::new()
    }
}

/// A project a sync can list, as [`ItsAPlanIssues::open`] read it or
/// [`ItsAPlanIssues::reopen`] found it kept.
struct Opened {
    resolved: Resolved,
    access: ProjectAccess,
    /// Who the key acts as, when Test & Sync asked.
    account: Option<Account>,
    /// What the project was read with, whose issues it trusts among it.
    access_key: AccessKey,
    /// The read that gave it.
    read: AccessRead,
    /// Who the project trusts, when that was kept with it.
    trusted: Option<Trusted>,
    /// What the key can't do that limits what Bruk can do, one sentence each.
    notes: Vec<String>,
    /// Where the server and key came from ([`Resolved::sources`]).
    sources: String,
}

/// Logs how the checks went (`itsaplan.check.passed`, `itsaplan.check.failed`), for the server's
/// host and the project.
fn log_check(
    ctx: &ModuleContext,
    resolved: &Resolved,
    level: LogLevel,
    outcome: &str,
    details: &str,
) {
    ctx.log().log(
        level,
        LOG_TARGET,
        &format!(
            "itsaplan.check.{outcome} host={} project={} {details}",
            resolved.server.host(),
            resolved.project
        ),
    );
}

/// `err` after `notes`, what Test & Sync's checks found, keeping its kind.
fn with_notes(err: ModuleError, notes: &[String]) -> ModuleError {
    if notes.is_empty() {
        return err;
    }
    let notes = notes.join(" ");
    match err {
        ModuleError::InvalidInput { message } => {
            ModuleError::invalid_input(format!("{notes} {message}"))
        }
        ModuleError::Other { message } => ModuleError::other(format!("{notes} {message}")),
        other => other,
    }
}

/// `err` followed by `sources`, for an error people can act on.
fn explained(err: ModuleError, sources: &str) -> ModuleError {
    match err {
        ModuleError::InvalidInput { message } => {
            ModuleError::invalid_input(format!("{} {sources}", sentence(&message)))
        }
        ModuleError::Other { message } => {
            ModuleError::other(format!("{} {sources}", sentence(&message)))
        }
        other => other,
    }
}

/// `days` for people (`"7 days"`).
fn days(days: u64) -> String {
    match days {
        0 => "0 days, so none".to_owned(),
        1 => "1 day".to_owned(),
        _ => format!("{days} days"),
    }
}

/// The Trusted authors section of a project's page: whose issues count as trusted, for Bruk's
/// switch below it.
fn trusted_authors_section() -> SettingsSection {
    let members = Field::new(settings::TRUST_MEMBERS, "Project members", FieldKind::Bool)
        .with_description("People It's a Plan lists among the project's members.")
        .with_default(json!(true));
    let roles = Field::new(settings::TRUST_ROLES, "Only these roles", FieldKind::StringList)
        .with_description(
            "Trusts only members with one of these roles, one per line: owner, member, or a custom role's name. Empty trusts every member. Reading their roles takes an API key whose owner has members_manage.read in the project.",
        )
        .with_visible_when(FieldCondition::equals(settings::TRUST_MEMBERS, true));
    let agents = Field::new(settings::TRUST_AGENTS, "AI agents", FieldKind::Bool)
        .with_description("Issues one of the project's AI agents created.")
        .with_default(json!(false));
    let synced = Field::new(
        settings::TRUST_SYNCED,
        "Issues synced from a repository",
        FieldKind::Bool,
    )
    .with_description(
        "Issues It's a Plan synced from GitHub, GitLab, Gitea, Forgejo or Bitbucket, whoever opened them there.",
    )
    .with_default(json!(false));
    SettingsSection::new("trusted_authors", "Trusted authors")
        .with_description(
            "Whose issues count as trusted, for Only queue issues from trusted authors below. An issue is trusted when any choice that's on covers it.",
        )
        .with_item(members)
        .with_item(roles)
        .with_item(agents)
        .with_item(synced)
}

impl IssueSourceProvider for ItsAPlanIssues {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(SOURCE_ID), "It's a Plan", "IP")
            .with_description("Issues from one It's a Plan project")
            .with_trusted_authors(TRUSTED_AUTHORS)
            .with_trusted_authors_description(TRUSTED_AUTHORS_NOTE)
    }

    fn filter_qualifiers(&self, kind: WorkKind) -> Vec<IssueFilterQualifier> {
        if kind != WorkKind::Issue {
            return Vec::new();
        }
        filters::filter_qualifiers()
    }

    /// The page as Bruk checks values with it (`ItsAPlanIssues::page`), reaching nothing: the
    /// Project pop-up offers what the server and key gave the last time the page was drawn.
    fn settings_schema(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        let pane = config::pane_values(ctx).unwrap_or_default();
        let list = self.project_list(ctx, &project.settings, &pane, None)?;
        Ok(Self::page(&pane, project, list))
    }

    /// The page as people see it (`ItsAPlanIssues::page`), its Project pop-up listing the
    /// projects the server and key the project uses can work in, or saying why it can't.
    fn settings_page(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        cancel: &CancelToken,
    ) -> Result<SettingsSchema, ModuleError> {
        let pane = config::pane_values(ctx).unwrap_or_default();
        let list = self.project_list(ctx, &project.settings, &pane, Some(cancel))?;
        Ok(Self::page(&pane, project, list))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        let values: &SettingsMap = &project.settings;
        let mut problems = Vec::new();
        if let Some(raw) = config::text(values, settings::PROJECT)
            && let Err(problem) = check_project_ref(raw)
        {
            problems.push(FieldProblem::new(settings::PROJECT, problem));
        }
        problems.extend(
            config::check_shared(values)
                .into_iter()
                .map(|(field, problem)| FieldProblem::new(field, problem)),
        );
        Ok(problems)
    }

    fn test_and_sync(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        // The project read by the checks is the one the sync lists from.
        let opened = self.open(ctx, project, true, cancel)?;
        self.sync(ctx, &opened, filters, cancel)
            .map_err(|err| with_notes(err, &opened.notes))
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let opened = self.open(ctx, project, false, cancel)?;
        self.sync(ctx, &opened, filters, cancel)
    }

    fn tracker_states(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        kind: WorkKind,
        cancel: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        if kind != WorkKind::Issue {
            return Err(ModuleError::unsupported("listing pull request states"));
        }
        let opened = self.open(ctx, project, false, cancel)?;
        Ok(opened
            .access
            .setup
            .columns
            .iter()
            .map(Column::tracker_state)
            .collect())
    }

    fn lookup_work(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        cancel: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        if target.kind != WorkKind::Issue {
            return Err(ModuleError::unsupported("looking up pull requests"));
        }
        let kept = if project.fresh_access {
            None
        } else {
            self.reopen(ctx, project)?
        };
        let opened = match kept {
            Some(opened) => opened,
            None => self.open(ctx, project, false, cancel)?,
        };
        // A 404 can be ambiguous. Only a successful read establishes the current state.
        self.with_sync(ctx, &opened, &[], cancel, |sync| sync.lookup(target.number))
            .map(Some)
    }

    /// Posts `body` with every `@handle` in it broken, so it mentions no one, and cut to what It's a
    /// Plan takes (`Comment::new`).
    fn comment_on_issue(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let issue = target.issue_number()?;
        let comment = Comment::new(body)?;
        self.change(ctx, project, cancel, |changes| {
            changes.comment(issue, &comment)
        })
    }

    fn update_labels(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let issue = target.issue_number()?;
        let Some(change) = LabelChange::new(add, remove) else {
            return Ok(());
        };
        self.change(ctx, project, cancel, |changes| {
            changes.update_labels(issue, &change)
        })
    }

    /// Moves the issue to a column by state type (`started`), by name (`In Review`), or by GitHub's
    /// `open`, `closed` and `not_planned` (`Target::find`).
    fn set_status(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        status: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let issue = target.issue_number()?;
        self.change(ctx, project, cancel, |changes| {
            changes.set_status(issue, status)
        })
    }
}
