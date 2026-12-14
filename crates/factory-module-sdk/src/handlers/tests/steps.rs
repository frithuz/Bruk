use factory_module_api::{
    StepTypeId,
    agent::{UsageReport, UsageScope},
    services::SessionEnvToken,
    steps::{
        StepExecOutcome, StepExecRequest, StepLogEntry, StepLogSink, StepPort, StepTypeDescriptor,
    },
    verification::OperationId,
};
use factory_module_protocol::MAX_ID;

use super::*;

type Invocation = (&'static str, StepExecRequest, CancelToken);

struct Steps(mpsc::Sender<Invocation>);

impl Module for Steps {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.steps"), "Steps", "1")
            .with_step_type(StepTypeId::from_static("first"))
            .with_step_type(StepTypeId::from_static("second"))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![
            Arc::new(Step("second", self.0.clone())),
            Arc::new(Step("first", self.0.clone())),
        ]
    }
}

struct Step(&'static str, mpsc::Sender<Invocation>);

impl WorkflowStepHandler for Step {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static(self.0), self.0, "S")
            .with_input(StepPort::text("lane", self.0).with_required(true))
            .with_output(StepPort::text("result", "Result"))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let lane = request.text_input("lane").unwrap();
        self.1
            .send((self.0, request.clone(), cancel.clone()))
            .unwrap();
        log.info(lane);
        log.warning(self.0);
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        match lane {
            "failed" => Ok(StepExecOutcome::failed("declined")),
            "error" => Err(ModuleError::other("provider failed")),
            _ => {
                ctx.secrets().get_picked(lane)?;
                let vars = ctx.environment().project_plain_vars(&request.env_token)?;
                Ok(StepExecOutcome::succeeded(self.0)
                    .with_output("result", &vars["lane"])
                    .with_usage(UsageReport::new(UsageScope::Turn).with_input_tokens(20)))
            }
        }
    }
}

fn invocation(lane: &str, attempt: u8) -> StepExecRequest {
    StepExecRequest::new("invoke", SessionEnvToken::new(format!("env-{lane}")))
        .with_run_id("run")
        .with_operation_id(OperationId::from_digest([attempt; 32]))
        .with_attempt(attempt.into())
        .with_project_id(17)
        .with_project_name("Project")
        .with_working_dir(format!("/work/{lane}"))
        .with_inputs(SettingsMap::from([("lane".into(), json!(lane))]))
}

#[test]
fn step_calls_use_registered_ids_and_preserve_failure_kinds() {
    let (tx, calls) = mpsc::channel();
    let host = connect_module(Steps(tx), |_, method, _, _| {
        assert_eq!(method, "callback.step_log");
        Ok(Value::Null)
    });
    for (id, lane) in [("first", "failed"), ("second", "error")] {
        let schema: SettingsSchema = host
            .request(
                "step.settings_schema",
                json!({"id":id}),
                &CancelToken::new(),
                WAIT,
            )
            .unwrap();
        assert_eq!(schema.field("lane").unwrap().label, id);
        let args = json!({"id":id, "log":1, "request":invocation(lane, 1)});
        let result = host.call("step.execute", args, &CancelToken::new(), WAIT);
        assert_eq!(calls.recv_timeout(WAIT).unwrap().0, id);
        if lane == "failed" {
            assert_eq!(result, Ok(json!(StepExecOutcome::failed("declined"))));
        } else {
            assert_eq!(
                result.unwrap_err().decode(),
                Some(ModuleError::other("provider failed"))
            );
        }
    }
}

#[test]
fn reject_invalid_step_arguments_before_running_any_handler() {
    let (tx, calls) = mpsc::channel();
    let host = connect_module(Steps(tx), |_, _, _, _| Err(RpcError::unknown()));
    let bad = |method, params| {
        assert_eq!(
            host.call(method, params, &CancelToken::new(), WAIT),
            Err(RpcError::invalid())
        )
    };
    for id in [Value::Null, json!(1), json!("missing")] {
        bad("step.settings_schema", json!({"id":id}));
        bad(
            "step.execute",
            json!({"id":id,"log":1,"request":invocation("ok", 1)}),
        );
    }
    for log in [Value::Null, json!("1"), json!(0), json!(MAX_ID + 1)] {
        bad(
            "step.execute",
            json!({"id":"first","log":log,"request":invocation("ok", 1)}),
        );
    }
    let request = invocation("ok", 1);
    bad("step.execute", json!({"id":"first","request":request}));
    bad("step.execute", json!({"id":"first","log":1,"request":[]}));
    for (key, value) in [
        ("step_id", json!("")),
        ("env_token", Value::Null),
        ("attempt", json!(-1)),
        ("attempt", json!(0)),
        ("operation_id", json!([1, 2])),
        ("operation_id", Value::Null),
        ("inputs", json!({"lane":true})),
        ("inputs", json!({})),
    ] {
        let mut request = json!(request);
        request[key] = value;
        bad(
            "step.execute",
            json!({"id":"first","log":1,"request":request}),
        );
    }
    assert!(calls.try_recv().is_err());
}

#[test]
fn a_bad_acknowledgement_stops_that_stream_without_reporting_a_step_error() {
    let (tx, calls) = mpsc::channel();
    let (sent, logs) = mpsc::channel();
    let host = connect_module(Steps(tx), move |_, method, params, _| {
        assert_eq!(method, "callback.step_log");
        sent.send(params).unwrap();
        Ok(json!(true))
    });
    let args = json!({"id":"first","log":7,"request":invocation("error", 1)});
    assert_eq!(
        host.call("step.execute", args, &CancelToken::new(), WAIT),
        Err(RpcError::protocol())
    );
    assert!(calls.recv_timeout(WAIT).unwrap().2.is_cancelled());
    assert_eq!(logs.try_iter().count(), 1);
}

#[test]
fn parallel_lanes_keep_requests_services_and_logs_scoped_during_cancellation() {
    let (tx, calls) = mpsc::channel();
    let (sent, logs) = mpsc::channel();
    let host = connect_module(Steps(tx), move |_, method, params, cancel| match method {
        "callback.step_log" => {
            sent.send((params.clone(), cancel.clone())).unwrap();
            if params["handle"] == 5 {
                assert!(cancel.wait_timeout(WAIT));
            }
            Ok(Value::Null)
        }
        "host.secrets.get_picked" => {
            assert_eq!(params, json!({"reference":"right","context":32}));
            Ok(Value::Null)
        }
        "host.environment.project_plain_vars" => {
            assert_eq!(params, json!({"token":"env-right"}));
            Ok(json!({"lane":"right"}))
        }
        _ => Err(RpcError::unknown()),
    });
    let stop = CancelToken::new();
    let left = invocation("left", 1);
    let right = invocation("right", 2);
    thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let args = json!({"id":"second","log":5,"pick_context":31,"request":left});
            host.call("step.execute", args, &stop, WAIT)
        });
        let (line, callback) = logs.recv_timeout(WAIT).unwrap();
        assert_eq!(line, json!({"handle":5,"value":StepLogEntry::info("left")}));
        let (_, received, left_token) = calls.recv_timeout(WAIT).unwrap();
        assert_eq!(received, left);

        let args = json!({"id":"second","log":6,"pick_context":32,"request":right});
        let result = host.call("step.execute", args, &CancelToken::new(), WAIT);
        let expected = StepExecOutcome::succeeded("second")
            .with_output("result", "right")
            .with_usage(UsageReport::new(UsageScope::Turn).with_input_tokens(20));
        assert_eq!(result, Ok(json!(expected)));
        let (_, received, right_token) = calls.recv_timeout(WAIT).unwrap();
        assert_eq!(received, right);
        for entry in [StepLogEntry::info("right"), StepLogEntry::warning("second")] {
            assert_eq!(
                logs.recv_timeout(WAIT).unwrap().0,
                json!({"handle":6,"value":entry})
            );
        }
        assert!(!left_token.is_cancelled());
        stop.cancel();
        assert_eq!(waiting.join().unwrap(), Err(RpcError::cancelled()));
        assert!(left_token.wait_timeout(WAIT));
        assert!(callback.wait_timeout(WAIT));
        assert!(!right_token.is_cancelled());
    });
}
