//! The shipped publisher is an ordinary standalone shell script. Run its
//! exact sections under the original environment, cancellation and lease
//! so each mutation has a durable dispatch. No inference from a step's
//! name, a custom command, a log message or an agent's claimed success.
use super::{StepEnv, audit::Audit, revision};
use crate::RunnerError;
use factory_module_api::CancelToken;
use factory_types::{ChildCommand, ChildError, ChildOutput};
use factory_workflow_runtime::audit::{Actor, Observation, sha256};
use factory_workflows::definitions::BrukCatalog;
use serde::Deserialize;
use std::{sync::LazyLock, time::Duration};

pub(super) struct Script {
    command: String,
    legacy: String,
    guard: String,
    commit: String,
    push: String,
    lookup: String,
    create: String,
    print: String,
}

impl Script {
    fn builtin() -> Option<Self> {
        let catalog = BrukCatalog::builtin_only();
        let document = catalog.resolve_workflow("fix-issue")?.document().ok()?;
        let command =
            document.machine()["states"]["publish"]["invoke"]["input"]["command"].as_str()?;
        let (guard, rest) = command.split_once("# bruk:publication commit\n")?;
        let (commit, rest) = rest.split_once("# bruk:publication push\n")?;
        let (push, rest) = rest.split_once("# bruk:publication lookup\n")?;
        let (lookup, rest) = rest.split_once("# bruk:publication create\n")?;
        let (create, print) = rest.split_once("# bruk:publication print\n")?;
        Some(Self {
            command: command.into(),
            legacy: [guard, commit, push, lookup, create, print].concat(),
            guard: guard.into(),
            commit: commit.into(),
            push: push.into(),
            lookup: lookup.into(),
            create: create.into(),
            print: print.into(),
        })
    }
}

pub(super) fn script(command: &str) -> Option<&'static Script> {
    static BUILTIN: LazyLock<Option<Script>> = LazyLock::new(Script::builtin);
    if !command.contains("BRUK_RUN_BRANCH") {
        return None;
    }
    let builtin = BUILTIN.as_ref()?;
    (command == builtin.command || command == builtin.legacy).then_some(builtin)
}

fn stage(
    action: &'static str,
    stage: &'static str,
    outcome: &'static str,
    operation: &str,
    branch: &str,
) -> Observation {
    Observation::new(action, stage, outcome)
        .field(
            "suboperation_id",
            sha256(format!("bruk.publication.v1/{operation}/{stage}")),
        )
        .field("publication_stage", stage)
        .field("remote_ref", format!("refs/heads/{branch}"))
}

struct Commands<'a> {
    shell: &'a ChildCommand,
    cancel: &'a CancelToken,
    script: &'a Script,
}

impl Commands<'_> {
    fn command(&self, body: &str) -> ChildCommand {
        // Repeat the isolated-worktree guard before each command. Never
        // interpolate a title, URL or other tool output into shell code.
        self.shell
            .clone()
            .arg(format!("{}{body}", self.script.guard))
    }

    fn query(&self, command: ChildCommand) -> Option<String> {
        let out = command
            .timeout(Duration::from_secs(8))
            .run_with_cancel(self.cancel)
            .ok()?;
        (out.success() && !out.output_incomplete).then(|| out.stdout_text().trim().to_owned())
    }

    fn remote_head(&self) -> Option<String> {
        let head = self.query(self.command(
            r#"
push_url=$(git remote get-url --push --all origin)
[ "$(printf '%s\n' "$push_url" | wc -l)" -eq 1 ] || exit 1
[ "$(git remote get-url --all origin)" = "$push_url" ] || exit 1
git ls-remote --refs origin "refs/heads/$branch"
"#,
        ))?;
        let (oid, _) = head.split_once('\t')?;
        revision::oid(oid).map(str::to_owned)
    }

    // Git may push to a fork even when gh defaults to the upstream PR base.
    // Keep an offline reference to the destination if the API is unavailable.
    fn push_target(&self) -> PushTarget {
        let remote = self
            .query(self.command("git remote get-url --push --all origin"))
            .and_then(|url| Remote::parse(&url));
        let id = remote.as_ref().and_then(|remote| {
            // A pushurl alone must never send gh credentials to a new host.
            let fetch = self.query(self.command("git remote get-url --all origin"))?;
            if Remote::parse(&fetch)?.host != remote.host {
                return None;
            }
            let url = format!("https://{}/{}", remote.host, remote.slug);
            let json = self.query(
                self.command(
                    r#"[ "${GH_HOST:-github.com}" = "$BRUK_PUSH_HOST" ] || exit 1
gh repo view "$BRUK_PUSH_URL" --json id,url"#,
                )
                .env("BRUK_PUSH_HOST", &remote.host)
                .env("BRUK_PUSH_URL", &url),
            )?;
            let repo: Repository = serde_json::from_str(&json).ok()?;
            (repo.url.eq_ignore_ascii_case(&url) && valid_id(&repo.id)).then_some(repo.id)
        });
        PushTarget { remote, id }
    }

    fn repository(&self) -> Option<Repository> {
        let json = self.query(self.command("gh repo view --json id,url"))?;
        let repo: Repository = serde_json::from_str(&json).ok()?;
        repo.host()?;
        valid_id(&repo.id).then_some(repo)
    }

    fn publisher(&self, repository: Option<&Repository>) -> Actor {
        let Some(host) = repository.and_then(Repository::host) else {
            return Actor::unknown();
        };
        let id = self.query(
            self.command(r#"gh api --hostname "$BRUK_GH_HOST" user --jq .id"#)
                .env("BRUK_GH_HOST", host),
        );
        match id.and_then(|id| id.parse::<u64>().ok()) {
            Some(id) if id != 0 => {
                Actor::new("publisher", &id.to_string(), "gh.api.user", "authenticated")
            }
            _ => Actor::unknown(),
        }
    }

    fn pull_request(&self, url: &str, mut fact: Observation) -> Observation {
        let Some((host, number)) = pr_number(url) else {
            return fact;
        };
        fact = fact
            .field("pull_request", number.to_string())
            .field("repository_host", host);
        let Some(json) = self.query(
            self.command(r#"gh pr view "$BRUK_PR" --json url,headRefOid,headRepository"#)
                .env("BRUK_PR", number.to_string()),
        ) else {
            return fact;
        };
        let Ok(pr) = serde_json::from_str::<PullRequest>(&json) else {
            return fact;
        };
        if pr.url == url
            && let Some(oid) = revision::oid(&pr.head_ref_oid)
        {
            fact = fact.field("pr_head", oid);
            if let Some(repo) = pr.head_repository
                && valid_id(&repo.id)
            {
                fact = fact.field("pr_repository_id", repo.id);
            }
        }
        fact
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-=".contains(&c))
}

fn host(url: &str) -> Option<&str> {
    let name = url.strip_prefix("https://")?.split_once('/')?.0;
    valid_host(name).then_some(name)
}

fn valid_host(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn pr_number(url: &str) -> Option<(&str, u64)> {
    let (_, number) = url.rsplit_once("/pull/")?;
    Some((host(url)?, number.parse().ok()?))
}

struct Remote {
    host: String,
    slug: String,
}

impl Remote {
    // Accept one conventional HTTPS or SSH owner/repository URL only. Never
    // copy userinfo, a local path, a query or the raw slug into the journal.
    fn parse(url: &str) -> Option<Self> {
        let (host, path) = if let Some(rest) = url.strip_prefix("git@") {
            rest.split_once(':')?
        } else {
            url.strip_prefix("https://")
                .or_else(|| url.strip_prefix("ssh://git@"))
                .or_else(|| url.strip_prefix("ssh://"))?
                .split_once('/')?
        };
        let path = path.strip_suffix('/').unwrap_or(path);
        let slug = path.strip_suffix(".git").unwrap_or(path);
        let (owner, name) = slug.split_once('/')?;
        let valid = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part.len() <= 100
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        };
        (valid_host(host) && valid(owner) && valid(name)).then(|| Self {
            host: host.to_ascii_lowercase(),
            slug: slug.to_ascii_lowercase(),
        })
    }
}

struct PushTarget {
    remote: Option<Remote>,
    id: Option<String>,
}

impl PushTarget {
    fn attach(&self, fact: Observation) -> Observation {
        let fact = fact.field("repository_id", self.id.as_deref().unwrap_or("unknown"));
        match &self.remote {
            Some(remote) => fact
                .field("repository_host", &remote.host)
                .field("repository_slug_sha256", sha256(&remote.slug)),
            None => fact.field("repository_host", "unknown"),
        }
    }
}

#[derive(Deserialize)]
struct Repository {
    id: String,
    url: String,
}

impl Repository {
    fn host(&self) -> Option<&str> {
        host(&self.url)
    }
    fn attach(&self, fact: Observation) -> Observation {
        fact.field("repository_id", &self.id)
            .field("repository_host", self.host().unwrap_or("unknown"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    url: String,
    head_ref_oid: String,
    head_repository: Option<HeadRepository>,
}

#[derive(Deserialize)]
struct HeadRepository {
    id: String,
}

type Output = Result<ChildOutput, ChildError>;

pub(super) fn publish(
    env: &StepEnv<'_>,
    shell: &ChildCommand,
    script: &Script,
    audit: &Audit,
    operation: &super::operation::Operation,
) -> Result<Output, RunnerError> {
    let cmd = Commands {
        shell,
        script,
        cancel: env.control.agent_cancel(),
    };
    let mut diagnostics = vec![];
    let mut incomplete = false;
    let fact =
        |action, kind, outcome| stage(action, kind, outcome, audit.operation_id(), env.branch_name);
    // Preserve stdout as the single PR URL and collect all diagnostics
    // for the ordinary (redacted) step transcript only.
    let mut run = |body: &str| {
        let mut out = operation
            .observe(cmd.command(body))
            .run_with_cancel(cmd.cancel)?;
        diagnostics.append(&mut out.stderr);
        out.stderr.clone_from(&diagnostics);
        incomplete |= out.output_incomplete;
        out.output_incomplete = incomplete;
        Ok::<_, ChildError>(out)
    };
    let before = revision::tip(&env.working_dir, "HEAD");
    audit.record(fact("git.prepare", "commit", "unknown"))?;
    let prepared = run(&script.commit);
    let candidate = revision::tip(&env.working_dir, "HEAD");
    let result = match &prepared {
        Ok(out) if out.success() && before != candidate => "confirmed",
        Ok(out) if out.success() => "unchanged",
        Ok(_) => "failed",
        Err(_) => "unknown",
    };
    let mut commit = fact("git.commit", "commit", result);
    if let Some(head) = &candidate {
        commit = revision::commit(&env.working_dir, head, &env.redactor, commit)
            .field("candidate_revision", head);
    }
    audit.record(commit)?;
    if !prepared.as_ref().is_ok_and(ChildOutput::success) {
        return Ok(prepared);
    }
    let head = candidate.as_deref().unwrap_or("unknown");
    let target = cmd.push_target();
    let push = |action, outcome| {
        target
            .attach(fact(action, "push", outcome))
            .field("candidate_revision", head)
            .actor(Actor::unknown())
    };
    // A resumed operation can have crashed immediately after a successful
    // push. The server's ref can prove the desired state, never who set it.
    if env.request.resume.is_some() && candidate.is_some() && cmd.remote_head() == candidate {
        audit.record(push("git.push.reuse", "confirmed").field("remote_head", head))?;
    } else {
        audit.record(push("git.push.dispatch", "unknown"))?;
        let pushed = run(&script.push);
        let successful = pushed.as_ref().is_ok_and(ChildOutput::success);
        let mut observed = push(
            "git.push.result",
            if successful { "confirmed" } else { "unknown" },
        );
        if let Ok(out) = &pushed
            && let Some(code) = out.status.code()
        {
            observed = observed.field("exit_code", code.to_string());
        }
        if successful && candidate.is_some() && revision::tip(&env.working_dir, "HEAD") == candidate
        {
            observed = observed.field("pushed_commit", head);
        }
        audit.record(observed)?;
        if !successful {
            return Ok(pushed);
        }
    }
    let repository = cmd.repository();
    let pr = |action, outcome| {
        let mut event = fact(action, "pull_request", outcome)
            .field("candidate_revision", head)
            .actor(Actor::unknown());
        if let Some(repo) = &repository {
            event = repo.attach(event);
        }
        event
    };
    audit.record(pr("pr.lookup", "unknown"))?;
    let lookup = run(&format!("{}printf '%s' \"$url\"", script.lookup));
    let Ok(out) = &lookup else { return Ok(lookup) };
    if !out.success() {
        return Ok(lookup);
    }
    let create = out.stdout.is_empty();
    let mut publisher = Actor::unknown();
    let output = if create {
        publisher = cmd.publisher(repository.as_ref());
        let mut request = pr("pr.create.dispatch", "unknown").actor(publisher.clone());
        if let Some(host) = repository.as_ref().and_then(Repository::host) {
            request = request.field("publisher_host", host);
        }
        audit.record(request)?;
        run(&format!("url=''\n{}{}", script.create, script.print))
    } else {
        // The value is data, not a fragment of shell code.
        let mut printed = operation
            .observe(cmd.command(&script.print))
            .env("url", out.stdout_text().as_ref())
            .run_with_cancel(cmd.cancel);
        if let Ok(out) = &mut printed {
            out.stderr.splice(..0, diagnostics);
            out.output_incomplete |= incomplete;
        }
        printed
    };
    let action = if create {
        "pr.create.result"
    } else {
        "pr.reuse"
    };
    let mut observed = if let Ok(out) = &output
        && out.success()
    {
        cmd.pull_request(out.stdout_text().trim(), pr(action, "confirmed"))
    } else {
        pr(action, "unknown")
    };
    if create && let Some(host) = repository.as_ref().and_then(Repository::host) {
        observed = observed.field("publisher_host", host);
    }
    audit.record(observed.actor(publisher))?;
    if let Ok(out) = &output
        && out.success()
        && !out.output_incomplete
    {
        crate::chart::published(env, &out.stdout_text());
    }
    Ok(output)
}

/// Recover Run can inspect remote state, even if the Mac stopped before
/// persisting a shell result. It cannot prove who set a ref, turn an
/// arbitrary shell step into a verifier, or supply a successful exit code.
pub(crate) fn reconcile(
    request: &crate::WorkflowRunRequest,
    cancel: &CancelToken,
    saved: &factory_workflow_runtime::checkpoint::HostState,
    work: &factory_workflows::machine::Work,
    id: factory_workflow_runtime::journal::OperationId,
) -> Vec<Observation> {
    use factory_secrets::{CancellationToken, RunSecretsCache};
    use std::collections::BTreeSet;

    if work.src != "bruk.shell"
        || !saved.is_isolated_worktree
        || saved.working_dir != request.runtime_root().join(crate::RUN_WORKTREE_DIR)
        || !saved.working_dir.join(".git").is_file()
        || request.validate_workspace(saved).is_err()
        || work.input["env"]
            .as_object()
            .is_some_and(|vars| vars.keys().any(|name| name != "PR_TITLE"))
    {
        return vec![];
    }
    let Some(script) = work.input["command"].as_str().and_then(script) else {
        return vec![];
    };
    let (vars, remove) = if let Some(resolver) = &request.secret_resolver {
        let token = CancellationToken::new();
        let stop = token.clone();
        let _registration = cancel.on_cancel(move || stop.cancel());
        let resolved =
            resolver.resolve_for_execution(request.project_id, &mut RunSecretsCache::new(), &token);
        if !resolved.failures.is_empty() {
            return vec![];
        }
        (
            resolved.agent_and_steps_env(),
            resolved.strip_from_child_env.clone(),
        )
    } else {
        (
            request.project_env.clone(),
            BTreeSet::from(["GH_TOKEN".to_owned()]),
        )
    };
    let shell = super::shell::base_command(
        request,
        &saved.working_dir,
        &request.command_path.resolve(),
        &remove,
    )
    .envs(vars)
    .env("BRUK_RUN_BRANCH", &saved.branch_name);
    let commands = Commands {
        shell: &shell,
        script,
        cancel,
    };
    let fact = |action, target| {
        stage(
            action,
            target,
            "unknown",
            &id.to_string(),
            &saved.branch_name,
        )
        .actor(Actor::unknown())
        .field("operation_id", id.to_string())
        .field("attempt", &work.id.attempt)
        .field("invocation", &work.invoke_id)
    };
    let mut push = commands
        .push_target()
        .attach(fact("git.push.reconcile", "push"));
    if let Some(remote) = commands.remote_head() {
        push = push.field("remote_head", remote);
    }
    let mut pr = fact("pr.reconcile", "pull_request");
    if let Some(repository) = commands.repository() {
        pr = repository.attach(pr);
    }
    if let Some(url) =
        commands.query(commands.command(&format!("{}printf '%s' \"$url\"", script.lookup)))
        && !url.is_empty()
    {
        pr = commands.pull_request(&url, pr);
    }
    vec![push, pr]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{git_ok, repo_with_origin, write_fake_cli};

    #[test]
    fn push_url_must_be_a_single_unambiguous_remote() {
        for url in [
            "https://user:password@github.com/org/repo",
            "https://github.com/org/repo?token=secret",
            "https://github.com/org/repo/other",
            "https://github.com/org/..",
            "git@github.com:a/b.git\ngit@github.com:c/d.git",
            "file:///tmp/local.git",
        ] {
            assert!(Remote::parse(url).is_none());
        }
        assert_eq!(
            Remote::parse("ssh://git@github.com/Fork/Repo.git")
                .unwrap()
                .slug,
            "fork/repo"
        );
    }

    #[test]
    fn push_uses_the_explicit_fork_and_never_queries_another_host() {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let bin = temp.path().join("bin");
        let calls = temp.path().join("calls");
        write_fake_cli(
            &bin,
            "gh",
            r#"#!/bin/sh
echo "$*" >> "$CALLS"
echo '{"id":"R_fork","url":"https://github.com/Fork/Repo"}'
"#,
        );
        let shell = ChildCommand::new("/bin/sh")
            .arg("-c")
            .current_dir(&repo)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("BRUK_RUN_BRANCH", "main")
            .env("CALLS", &calls)
            .env_remove("GH_HOST")
            .new_session();
        let cmd = Commands {
            shell: &shell,
            cancel: &CancelToken::new(),
            script: &Script::builtin().unwrap(),
        };
        git_ok(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:upstream/repo.git",
            ],
        );
        let push = |url| {
            git_ok(&repo, &["remote", "set-url", "--push", "origin", url]);
            cmd.push_target()
                .attach(Observation::new("git.push.dispatch", "push", "unknown"))
        };
        let fact = push("https://github.com/Fork/Repo.git");
        assert_eq!(fact.fields["repository_id"], "R_fork");
        assert_eq!(fact.fields["repository_host"], "github.com");
        assert_eq!(fact.fields["repository_slug_sha256"], sha256("fork/repo"));
        assert!(!format!("{fact:?}").contains("fork/repo"));
        let other = push("git@github.com:other/repo.git");
        assert_eq!(other.fields["repository_id"], "unknown");
        assert_eq!(other.fields["repository_slug_sha256"], sha256("other/repo"));
        let external = push("git@outside.example:fork/repo.git");
        assert_eq!(external.fields["repository_id"], "unknown");
        assert_eq!(external.fields["repository_host"], "outside.example");
        assert_eq!(
            std::fs::read_to_string(calls).unwrap(),
            "repo view https://github.com/fork/repo --json id,url\nrepo view https://github.com/other/repo --json id,url\n"
        );
    }
}
