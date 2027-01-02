//! Play the selected portion of a script against the live event fold.
//! Nothing in this module starts a process or contacts a provider.
use super::{definition::Definition, edits::Edit, *};
use factory_workflows::{TerminalBadgeTone, TerminalLine, ToolStatusTone as Tone, output::Stream};

impl Example {
    pub fn play(
        &self,
        project: &Project,
        overview: &ProjectWorkflowsOverview,
        start: i64,
    ) -> (View, History) {
        let release =
            (project.name == "api-gateway" && self.number == 42).then(View::release_examples);
        let Definition { steps, diagram } = Definition::new(
            overview,
            &self.workflow,
            Some(self),
            release.as_ref().map(|(steps, _)| steps.as_slice()),
        );
        let mut view = View::starting(&project.name, &self.workflow, self.number);
        view.work_key.clone_from(&self.work);
        let id = format!("demo-{}-{}", project.id, self.number);
        let mut history = History::new(id.clone(), project.id, start * 1000);
        let mut writer = history.writer(&mut view, start * 1000);
        writer.event(RunnerEvent::RunStarted {
            run_id: id,
            run_number: self.number,
            branch_name: self.branch.clone(),
            worktree_path: format!("~/.bruk/worktrees/run-{}", self.number).into(),
            is_isolated_worktree: true,
            steps,
        });
        writer.event(RunnerEvent::ChartStarted { diagram });
        writer.record(RunFact::ContextV1 {
            task: self.task.clone(),
        });
        writer.snapshot(&[], None);
        if let Some((rows, files)) = release {
            writer.release(rows, files);
        } else {
            writer.sample(self, project);
        }
        // Like the live elapsed clock, this is presentation state for a
        // run which has yet to send its final total.
        if !view.execution_state.is_terminal() {
            if view.execution_state == State::NeedsApproval {
                view.subtitle.clone_from(&self.task);
            }
            view.total_elapsed = format!("{}:{:02}", self.age / 60, self.age % 60);
        }
        (view, history)
    }
}

impl Writer<'_> {
    pub(super) fn snapshot(&mut self, edits: &[Edit], gate: Option<String>) {
        let key = format!("{}-{}", self.history.session, self.history.events.len());
        let previous = self
            .view
            .facts
            .changes
            .latest
            .iter()
            .flat_map(|s| &s.files)
            .map(|f| f.file.clone())
            .collect::<Vec<_>>();
        let attempt = self.attempt();
        let update = edits::snapshot(
            key,
            &previous,
            edits,
            (!edits.is_empty()).then_some(attempt.as_str()),
            gate,
        );
        self.record(RunFact::ChangesV1 {
            update: Box::new(update),
        });
        if !edits.is_empty() {
            let mut diffs = self.view.diffs.clone();
            for Edit(diff) in edits {
                diffs.retain(|d| d.path != diff.path);
                diffs.push(diff.clone());
            }
            self.event(RunnerEvent::DiffUpdated { diffs });
        }
    }
    fn call(&mut self, verb: &str, target: &str, stream: Stream, result: &str, code: Option<i32>) {
        let failed = code.is_some_and(|n| n != 0);
        let status_text = code.map_or_else(|| "Done".to_owned(), |code| format!("Exit {code}"));
        self.entry(
            StepTranscriptEntry::ToolCall {
                record: None,
                verb: verb.into(),
                target: target.to_owned(),
                status_text,
                status_tone: if failed { Tone::Error } else { Tone::Success },
                output_lines: result
                    .lines()
                    .take(4)
                    .map(|line| TerminalLine {
                        badge: None,
                        badge_tone: TerminalBadgeTone::Info,
                        text: line.into(),
                        muted_suffix: None,
                    })
                    .collect(),
                expanded: false,
            },
            Some((stream, result.to_owned())),
            code,
        )
    }
    fn write_files(&mut self, edits: Vec<Edit>) {
        for edit in &edits {
            self.call("Edited", &edit.0.path, Stream::Edits, &edit.result(), None);
        }
        self.snapshot(&edits, None);
    }
    pub(super) fn message(&mut self, text: &str) {
        let badge = self.view.active_provider_name.clone();
        self.entry(
            StepTranscriptEntry::AgentTurn {
                record: None,
                badge,
                attempt_banner: None,
                body: text.into(),
            },
            None,
            None,
        );
        self.record(RunFact::FinalMessageV1 {
            attempt: self.attempt(),
            text: text.into(),
        });
    }
    fn review(&mut self, request: &AttentionRequest) {
        let AttentionRequestBody::Review(review) = &request.body else {
            return;
        };
        let row = self.view.active_step_index;
        self.snapshot(&[], Some(request.id.clone()));
        self.position(Some(&request.id), None);
        self.timing(Timing::Wait {
            reason: WaitingFor::Review,
        });
        self.notice(&request.why_text);
        self.notice(&review.summary);
        self.notice(&review.tests_summary);
        self.event(RunnerEvent::ApprovalRequested {
            gate_id: request.id.clone(),
            step_index: row,
            node_path: self.view.steps[row].node_path.clone(),
            step_title: self.view.steps[row].title.clone(),
            prompt: request.timeout_footer.clone(),
            branch_name: review.branch.clone(),
            base_branch: review.base_branch.clone(),
            diff_summary: review.files.clone(),
            choices: review.choices.clone(),
        });
    }

    fn wait(&mut self, request: &AttentionRequest) {
        if matches!(request.body, AttentionRequestBody::Review(_)) {
            self.review(request);
            return;
        }
        self.position(Some(&request.id), None);
        self.notice(&request.why_text);
        let reason = match &request.body {
            AttentionRequestBody::Question(q) => {
                self.notice(&q.prompt);
                WaitingFor::Questions
            }
            AttentionRequestBody::Permission(p) => {
                self.notice(&p.command);
                WaitingFor::Permission
            }
            AttentionRequestBody::LoopExhausted(detail) => {
                self.notice(&detail.last_error);
                WaitingFor::Setup
            }
            _ => WaitingFor::Setup,
        };
        self.timing(Timing::Wait { reason });
        self.status(if reason == WaitingFor::Questions {
            Step::WaitingForAnswers
        } else {
            Step::Paused
        });
    }

    fn sample(&mut self, example: &Example, project: &Project) {
        let last = self.view.steps.len() - 1;
        let until = if example.state == State::Succeeded {
            last
        } else {
            example.row.min(last)
        };
        let review = example.request.as_ref().and_then(|req| match &req.body {
            AttentionRequestBody::Review(detail) => Some(detail),
            _ => None,
        });
        let total = if example.state.is_terminal() {
            (2 + example.number % 10) as i64 * 60000
        } else if example.request.is_some() {
            180000
        } else {
            example.age.min(360) * 1000
        };
        let started = self.history.started_ms;
        let slot = total / (until + 1) as i64;
        let git = StepGitInfo {
            mode_badge: "Worktree".into(),
            machine: example.machine.clone(),
            branch: example.branch.clone(),
            checkout: format!("Worktree of {}", project.root_path.display()),
            working_dir: format!("~/.bruk/worktrees/run-{}", example.number),
        };
        for i in 0..=until {
            let row = &self.view.steps[i];
            let gate = row.step_kind == "approval_gate";
            let shell = row.step_kind == "shell_command";
            let provider = if gate {
                "You"
            } else if shell {
                &example.machine
            } else if i == until {
                &example.agent
            } else {
                &row.actor_badge
            };
            let agent = StepAgentInfo {
                agent_name: provider.to_owned(),
                provider: provider.to_owned(),
                ..Default::default()
            };
            if i == 1
                && let Some(request) = &example.request
                && let AttentionRequestBody::LoopExhausted(detail) = &request.body
            {
                let check = StepAgentInfo {
                    agent_name: example.machine.clone(),
                    provider: example.machine.clone(),
                    ..Default::default()
                };
                let remaining = total - slot;
                let per = remaining / i64::from(detail.attempts_used);
                for turn in &detail.attempts {
                    self.begin(i, agent.clone(), git.clone(), Some(turn.attempt));
                    self.now += per / 2;
                    self.message(&turn.summary);
                    self.finish(Step::Done, None, None, 0, (0, 0));
                    self.begin(i + 1, check.clone(), git.clone(), Some(turn.attempt));
                    self.now = started + slot + per * i64::from(turn.attempt);
                    let last = turn.attempt == detail.attempts_used;
                    let output = if last {
                        &detail.last_error
                    } else {
                        &turn.summary
                    };
                    self.call("Ran", "npm test", Stream::Stderr, output, Some(1));
                    if last {
                        self.wait(request);
                        return;
                    }
                    self.finish(Step::Done, Some(1), None, 1, (0, 0));
                }
            }
            self.begin(i, agent, git.clone(), None);
            self.now += slot / 2;
            let failed = i == until && example.state == State::Failed;
            if i == 0 {
                self.call(
                    "Read",
                    "README.md",
                    Stream::Result,
                    &format!("# {}\n\nRun the checks with npm test.\n", project.name),
                    None,
                );
            }
            if i == 1 && !gate {
                if let Some(review) = review {
                    self.write_files(auth::files());
                    self.message(&review.summary);
                } else {
                    self.write_files(vec![Edit::replacement(
                        "CHANGELOG.md",
                        "",
                        &format!("- {}", example.task),
                    )]);
                    self.message("I updated the changelog.");
                }
            }
            if failed {
                let error = "The build stopped because the package could not be resolved.";
                self.call("Ran", "npm test", Stream::Stderr, error, Some(1));
                self.entry(
                    StepTranscriptEntry::Failure {
                        record: None,
                        message: error.into(),
                    },
                    None,
                    None,
                );
            } else if shell && (i != until || example.request.is_none()) {
                let text =
                    review.map_or("All checks passed.", |detail| detail.tests_summary.as_str());
                self.call("Ran", "npm test", Stream::Stdout, text, Some(0));
            }
            self.now = started + slot * (i + 1) as i64;
            if i == until
                && let Some(req) = &example.request
            {
                self.wait(req);
                return;
            }
            if i == until && !example.state.is_terminal() {
                if example.state == State::Paused {
                    self.end(State::Paused, "Paused by the operator");
                }
                return;
            }
            let usage = if i == 0 {
                (
                    36_000 + u64::from(example.number) * 2300,
                    300_000 + u64::from(example.number) * 20_000,
                )
            } else {
                (0, 0)
            };
            self.finish(
                if failed { Step::Failed } else { Step::Done },
                (failed || shell).then_some(i64::from(failed)),
                gate.then_some("approve"),
                0,
                usage,
            );
        }
        self.end(example.state, &example.summary());
    }

    fn release(&mut self, mut rows: Vec<RunStepDetail>, files: Vec<DiffFileChange>) {
        // Bind the example's static configuration and declared I/O to
        // the plan. Every result, start, retry and wait comes from events.
        self.view.active_modules_count = 4;
        for (step, source) in self.view.steps.iter_mut().zip(&mut rows) {
            step.inputs = std::mem::take(&mut source.inputs);
            step.outputs = std::mem::take(&mut source.outputs);
            step.next_callout = source.next_callout.take();
        }
        for (i, seconds, tokens, micros) in [(0, 41, 16900, 90000), (1, 72, 30200, 200000)] {
            let row = &mut rows[i];
            self.begin(i, row.agent.clone(), row.git.clone(), None);
            self.now += seconds * 1000;
            for entry in std::mem::take(&mut row.transcript) {
                if let StepTranscriptEntry::ToolCall { verb, .. } = &entry
                    && verb == "Edited"
                {
                    continue;
                }
                self.example_entry(entry);
            }
            if i == 1 {
                self.write_files(vec![Edit(files[2].clone())]);
            }
            self.finish(Step::Done, None, None, 0, (tokens, micros));
        }
        let row = &mut rows[2];
        self.begin(2, row.agent.clone(), row.git.clone(), Some(1));
        self.now += 45000;
        self.write_files(vec![Edit(files[0].clone())]);
        for entry in &row.transcript {
            if let StepTranscriptEntry::ToolCall { verb, .. } = entry
                && verb == "Ran"
            {
                self.example_entry(entry.clone());
            }
        }
        self.now += 10000;
        self.call(
            "Ran",
            "npm test",
            Stream::Stderr,
            "FAIL src/version.test.ts\n2 assertions failed\n",
            Some(1),
        );
        self.finish(Step::Done, Some(1), None, 1, (54300, 550000));
        self.begin(2, row.agent.clone(), row.git.clone(), Some(2));
        for entry in &row.transcript {
            if matches!(entry, StepTranscriptEntry::AgentTurn { .. }) {
                self.example_entry(entry.clone());
            }
        }
        self.now += 36000;
        self.write_files(vec![Edit(files[1].clone())]);
        for entry in std::mem::take(&mut row.transcript) {
            if entry.running() {
                self.example_entry(entry);
            }
        }
        // Static labels of the old release example. These remain for
        // the original step inspector until the run-page switch.
        let step = &mut self.view.steps[2];
        step.loop_badge = row.loop_badge.take();
        step.progress = row.progress.clone();
        self.view.attempt_summary = Some("attempt 2 of 5".into());
    }

    fn example_entry(&mut self, entry: StepTranscriptEntry) {
        let mut code = None;
        let result = match &entry {
            StepTranscriptEntry::ToolCall { output_lines, .. } => {
                if !entry.running() {
                    code = Some(0);
                }
                let text = output_lines
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((Stream::Stdout, text))
            }
            StepTranscriptEntry::AgentTurn { body, .. } if self.view.active_step_index < 2 => {
                self.record(RunFact::FinalMessageV1 {
                    attempt: self.attempt(),
                    text: body.clone(),
                });
                None
            }
            _ => None,
        };
        self.entry(entry, result, code);
    }
}
