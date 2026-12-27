# Issue sources

A module can contribute an issue source (`issues.backend`) for issues, pull requests or both.
Projects connect sources under **Project Settings › Issues & intake › Sources**. Bruk draws
the settings from the source's `SettingsSchema` and stores them per project
(`SettingsScope::Project`). Multiple sources can feed the same Work Queue. Comments, status
changes and the `agent-working` label go through the source the run's work came from.

Only kinds with enabled intakes participate in [syncs](../projects/issues.md#syncing).
If the module is off or fails to start, Bruk keeps its connections and intakes, displays a
warning and blocks automatic starts from the unavailable source.
See GitHub (`crates/factory-module-github`) and It's a Plan (`crates/factory-module-itsaplan`)
for examples.

Implement `issues::IssueSourceProvider`, list its id in the manifest, and return it from
`Module::issue_sources`:

```rust
use factory_module_api::issues::{
    Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
    IssueSourceDescriptor, IssueSourceProvider, WorkKind, standard,
};

struct Boards;

impl IssueSourceProvider for Boards {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static("boards"), "Boards", "Bd")
            .with_description("Cards from one board")
            .with_trusted_authors("board members")
    }

    fn filter_qualifiers(&self, _kind: WorkKind) -> Vec<IssueFilterQualifier> {
        vec![IssueFilterQualifier::new(standard::LABEL, "Has label", "Card label")]
    }

    fn settings_schema(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("board", "Boards")
                .with_item(Field::new("board", "Board", FieldKind::text()).with_required(true))
                .with_item(Field::new("token", "Token", FieldKind::secret_picker()).with_required(true)),
        ))
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let board = project.text_setting("board").unwrap_or_default();
        let token = ctx.secrets().get_picked(project.text_setting("token").unwrap_or_default())?;
        // ... ask the tracker, applying `filters` where it can ...
        Ok(IssueList::new(board, cards).with_server_filtered(true))
    }

    // Implement comment_on_issue and update_labels, plus set_status when supported.
}

impl Module for BoardsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.boards"), "Boards", "0.1.0")
            .with_capability(Capability::network(["api.boards.example"]))
            .with_capability(Capability::Secrets)
            .with_issue_source(IssueSourceId::from_static("boards"))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(Boards)]
    }
}
```

Source ids are unique across modules, as agent ids are: Bruk refuses a module whose source another
module already provides, or whose manifest and `issue_sources` disagree. Bruk asks for each source's
`descriptor` and each declared kind’s `filter_qualifiers` at startup and when the module is turned on. Keep them constant.
Project-scoped calls receive an `IssueProject` with Bruk's id for it, its name and folder, its `origin`
remote's URL (for settings to start from, as GitHub's repository does), and the values on the
source's settings page for it, defaults filled in. A secret picker field lets people pick a token
from Bruk's secrets; read it with `get_picked` when it's needed. A module with two sources shares
one settings map per project between them, so their field ids must differ.

| Method | Called for |
|---|---|
| `settings_schema`, `validate_settings` | The settings page, read offline before every call and save to fill in defaults and check values, and checking values before Bruk saves them |
| `settings_page` | Drawing the settings page, when it's shown and after each change on it is saved: `settings_schema` unless the page offers what the tracker has (see [Settings pages](#settings-pages)) |
| `test_and_sync` | *Test & Sync* on the settings page: say what's wrong with the settings, then list as `list_issues` does |
| `list_issues` | Issue discovery and filtered searches. Syncs are serialized per source. Different sources can sync concurrently (see [Completed issues](#completed-issues)) |
| `list_pull_requests` | Pull request discovery and filtered searches |
| `tracker_states` | All states for a project and work kind, including final states |
| `lookup_work` | Reading one item by kind and number, even when it falls outside a list |
| `comment_on_issue` | Post a comment to an issue or pull request |
| `comment_for_operation` | Post through `bruk.comment` with a durable operation ID. Defaults to `comment_on_issue` |
| `comment_verifier` | Optionally provide a read-only receipt lookup during recovery |
| `update_labels` | `bruk.status` label updates, and the `agent-working` label while a run works on an issue, when the project adds it |
| `set_status` | `bruk.status` with `input.status` in the tracker's own words (GitHub accepts `open`, `closed` and `not_planned`) |

When a tracker supports durable request IDs, attach the `OperationId` from `comment_for_operation`
to the original post. An [operation verifier](verification.md) may read the exact receipt on
**Recover Run**. It receives only an ID and cancellation token. If the tracker cannot prove
who posted a comment or recover the result for that ID, leave `comment_verifier` at its default.
Searching by body or checking a current label cannot establish the outcome.

## Local tracker packages

List each source ID under `manifest.contributions.issue_sources`. The Rust SDK registers
your providers and routes calls to the instance that supplied each descriptor. Other
[protocol](protocol.md) implementations return the descriptors in `module.init` and handle
the following methods. All take the source ID as `params.id`. Bruk reads qualifiers once for
each advertised kind before making the source available.

| Method under `issues.` | Other parameters | Result |
|---|---|---|
| `filter_qualifiers` | `kind` | Qualifiers for this kind |
| `settings_schema`, `settings_page` | `project` | Settings schema |
| `validate_settings` | `project` | Field problems |
| `test_and_sync`, `list_issues`, `list_pull_requests` | `project`, `filters` | Issue list |
| `tracker_states` | `project`, `kind` | Tracker states |
| `lookup_work` | `project`, `target` | Issue or `null` |
| `comment_on_issue` | `project`, `target`, `body` | `null` |
| `comment_for_operation` | `project`, `target`, `body`, `operation_id` | `null` |
| `update_labels` | `project`, `target`, `add`, `remove` | `null` |
| `set_status` | `project`, `target`, `status` | `null` |

The [example requests](../../protocol/1.0/examples/requests.ndjson) show a pull request
filter and a label update. Use `issue` or `pull_request` for the kind. The project carries
its ID, name, root path, optional Git remote and settings. Resolve a picked credential
through the context of the current call. Keep the supplied operation ID for a verifiable
comment so you can recognize it if the connection drops.

## Work kinds and targets

Since API 0.5, `IssueSourceDescriptor::new` declares issues alone. To offer both kinds, use
`.with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])`. This sets the full set of kinds.
Return an `IssueList` from each listing method. Leave `Issue::pull_request` empty in
`list_issues`. In `list_pull_requests`, attach the branch, base branch, full head commit ID,
draft flag and fetch ref with
`issue.with_pull_request(PullRequest::new(branch, base, head_commit, draft, fetch_ref))`.
Bruk drops items of the wrong kind or with numbers at or above `ISSUE_NUMBER_LIMIT`.

For comments, labels and status, Bruk passes a `WorkTarget` with the item's `kind` and `number`.
Use both when choosing what to update. An issue and a pull request can share a number.
If your source handles only issues, `target.issue_number()?` rejects pull requests before you
send a change. Bruk only requests changes for kinds the source declares in its descriptor.

Bruk calls these methods from worker threads while the module is on, holding the module busy, so it can't
be turned off under a sync. Errors are shown to people with the secrets the module read removed.

## Tracker states and individual reads

Implement `tracker_states(ctx, project, kind, cancel)` to return a `Vec<TrackerState>` in display
order. Give each state a stable, unique ID within that project and kind, a display name and an
`is_final` flag. For example, both `TrackerState::new("merged", "Merged", true)` and
`TrackerState::new("declined", "Declined", true)` describe closed pull requests. A project can
count only merged work as done while still recognizing declined work as closed.

Use `Issue::with_tracker_state` to include the current state on each list and lookup result.
Keep the same ID if the display name changes. Supply `completed_at` when you know the completion
time. A final state can be known even when the time is unavailable.

Implement `lookup_work(ctx, project, target, cancel)` to check a `WorkTarget` independently
of filters and completion windows. Return the full `Ok(Some(issue))`, including fields used
for filtering, author trust, state, timestamps and any pull request details. Bruk rejects a
response with the wrong kind or number. Reserve `Ok(None)` for a confirmed missing item.
Return `Err` for access problems, network failures, cancellation or any uncertain answer.
Both methods default to an unsupported-operation error.

## Settings pages

Since API 0.4, a page can offer what the tracker has: a pop-up of the projects a picked key can
reach, say, as It's a Plan's Project does. Bruk reads a source's settings two ways:

- `settings_page` is the page people see. Bruk reads it when the page is shown and again after
  each change on it is saved, so a field can follow the fields above it. Read the tracker here,
  stopping once its `CancelToken` fires, and keep what you read. When the tracker can't be read,
  say why on the page (in the field's description or a `Notice` under it) rather than failing,
  so people can fix the fields above.
- `settings_schema` is the same page read offline. Bruk reads it before every call and every
  save, to fill in defaults and check values, so it reaches nothing and offers what
  `settings_page` last read. A `Choice` field only accepts its own options, so keep a value
  that's already saved among them, listed or not, or saving any other field is refused.

Without `settings_page`, the page is `settings_schema`. Don't mark a field that follows others
`required`: a required field left blank keeps every other field on the page from being saved,
the ones it follows among them. A `Choice` with no options and no custom value draws its pop-up
disabled, so its description should say what to set first.

## Issue fields

An `Issue` has a number below `ISSUE_NUMBER_LIMIT` (Bruk calls it `#<number>`, and leaves out an
issue whose number isn't), a URL, labels, assignees, the author and milestone, comment count and
dates, and `author_trusted`: whether whoever opened it has a say over the project. Since API 0.4,
a tracker that names its issues otherwise sets `key` (`Issue::with_key("MKT-12")`), and Bruk
names the issue by it wherever it would say `#<number>`: in the Work Queue, in Run… (where
searching for it finds the issue), in the prompt an agent gets, in run titles and in
`{{ inputs.<name>.key }}`. It goes into the agent's prompt, so it has to be one word: at most
`ISSUE_KEY_MAX_CHARS` (64) letters, digits and `-_.:/#`. Bruk names an issue whose key isn't such
a word `#<number>`, as it does one without a key. Projects can
queue only trusted authors' issues, since anyone who can open an issue writes what the agent reads.
Since API 0.4, the descriptor names those people in your words:
`with_trusted_authors("board members")`, a plural noun phrase in lower case (`"trusted authors"`
unless you say), goes in the switch that queues only their issues (**Only queue issues from board
members**) and in why anyone else's wait in Unmatched (*Opened by @bob, not one of the project's
board members*, or *Opened by someone not among the project's board members* for an issue without
an author). `with_trusted_authors_description(…)` replaces Bruk's line under the switch, to say who
counts and where people choose; GitHub says "members and collaborators" and keeps Bruk's
line, and It's a Plan points to the choices on its settings page.
Return `with_complete(false)` when the list stopped short of every match, and Bruk takes nothing out
of the queue because the list lacks it.

## Completed issues

Include recently completed work in discovery. The source controls how far back to look.
Use `Issue::with_completed_at` for a known ISO 8601 timestamp. Bruk treats a timestamp or
a final tracker state as evidence that the item is closed.

By default, closed items count as **Done**. A project can instead select specific state IDs
for each source and kind of work in [What counts as done](../projects/issues.md#worked-on-and-done).
On the next sync, Bruk matches the state ID on each verified item against that selection.
A selected state counts even without a timestamp. Closed items outside the selection stay
out of discovery results in the queue and cannot start runs. Include the state ID even
when you supply a timestamp.

A run ending on open work puts the item in **Worked on**. The run outcome is independent
of tracker completion. Active runs continue, and manually stopped items stay in Worked on.
Bruk calls `lookup_work` for known items missing from discovery, even after a complete list.
It checks open work on every sync, along with cards outside Done and completions an enabled
intake can repeat. It checks other closed work up to 20 items per source and kind on each sync,
so a change to an old closed item can take several syncs to show. It doesn't look up merged pull
requests again, except after a new choice of what counts as done.
Return the current state and any known completion time. An error or `Ok(None)` leaves the
previous record in place.

Bruk also calls `lookup_work` once right before every automatic start: after a sync, when a run
ends and when a workflow becomes available. The run gets the title and text you return, and starts
only if the item is still open (or completed work its intake repeats), comes from a trusted author
and matches the intake. Filters only your tracker can check keep the last sync's result, without
another search. After an error, Bruk starts nothing more from your source by itself until its next
sync. `Ok(None)` leaves that one item waiting for a sync to return it. Starts people make by hand
call nothing.

For this call `project.fresh_access` is true. If you keep project access or trusted authors between
calls, read them again. In other calls it is false, and absent from the JSON a standalone module
gets, so lookups during a sync can go on sharing them.

## Filters

Each intake has a list of `IssueFilterClause`s. The first eligible match wins.
Return the qualifiers in editor order from `filter_qualifiers(kind)`. Bruk checks `list_issues` and `test_and_sync` filters against issue
qualifiers and `list_pull_requests` filters against pull request qualifiers. An unsupported
qualifier causes the call to fail.

Bruk first requests an unfiltered list. It checks *standard qualifiers* (`issues::standard`)
locally, including `label`, `assignee`, `author`, `milestone`, `mentions`, `no`, `in_title`,
`in_body`, `text`, `comments`, `created`, `updated`, and `raw_query` for a search
expression made of those. Offer one of these ids and it gets Bruk's checks and wording ("has label
bug", "Missing label bug").

For qualifiers only your tracker can check (such as GitHub's `involves`), Bruk requests the
intake's filtered list when needed. Return `with_server_filtered(true)` to confirm matches.
A partial filtered list proves only the matches it includes. If Bruk can't verify a candidate,
the sync for that kind fails so a later intake won't take it by mistake. Give custom qualifiers
a `summary` and `negated_summary` (for example, `"involves {value}"`).
