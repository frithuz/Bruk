//! The only host callbacks allowed inside a transition are pure computations.
//! Named invocations become pending work even when their source is a composite.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::Value;
use xmachines_runtime::{Registry, step::async_logic};

use crate::NodePath;

// In 8.0.1 the runtime allocates children before evaluating entry
// actions and invocation inputs. Reporting an error to it at this point
// makes it try to stop a child that has no snapshot yet, which panics.
// Bindings are synchronous and pure. Complete initialization with an empty
// object, then fail the enclosing turn before publishing any of its work.
// Scope this to the calling thread and restore any enclosing computation.
thread_local! {
    static FAILURE: Cell<Option<String>> = const { Cell::new(None) };
}

pub(super) fn evaluate<T>(f: impl FnOnce() -> T) -> (T, Option<String>) {
    FAILURE.with(|slot| {
        let outer = slot.take();
        let value = f();
        (value, slot.replace(outer))
    })
}

type Guard = Arc<dyn Fn(&Value, &Value, &Value) -> Result<bool, String> + Send + Sync>;
type Delay = Arc<dyn Fn(&Value, &Value) -> Result<u64, String> + Send + Sync>;
type Expr = Arc<dyn Fn(&Value, &Value, Option<&Value>) -> Result<Value, String> + Send + Sync>;
type Context = Arc<dyn Fn(Option<&Value>) -> Result<Value, String> + Send + Sync>;

#[derive(Default, Clone)]
pub struct Bindings {
    sources: BTreeSet<String>,
    guards: BTreeMap<String, Guard>,
    delays: BTreeMap<String, Delay>,
    expressions: BTreeMap<String, Expr>,
    contexts: BTreeMap<String, Context>,
    pub(crate) project: Option<fn(&Value) -> Value>,
    pub(super) paths: BTreeMap<String, NodePath>,
}

impl Bindings {
    /// Register a source name once for all of its call sites.
    pub fn invoke(&mut self, src: impl Into<String>) -> Result<&mut Self, String> {
        let src = src.into();
        if src.trim().is_empty() {
            return Err("An invocation needs a nonempty source name".into());
        }
        self.sources.insert(src);
        Ok(self)
    }

    pub fn path(&mut self, invoke_id: impl Into<String>, path: NodePath) -> &mut Self {
        self.paths.insert(invoke_id.into(), path);
        self
    }

    /// The arguments are context, event and guard params.
    pub fn guard(
        &mut self,
        name: impl Into<String>,
        f: impl Fn(&Value, &Value, &Value) -> Result<bool, String> + Send + Sync + 'static,
    ) -> &mut Self {
        self.guards.insert(name.into(), Arc::new(f));
        self
    }

    /// Compute milliseconds from the context and event at scheduling time.
    pub fn delay(
        &mut self,
        name: impl Into<String>,
        f: impl Fn(&Value, &Value) -> Result<u64, String> + Send + Sync + 'static,
    ) -> &mut Self {
        self.delays.insert(name.into(), Arc::new(f));
        self
    }

    /// Bind a compiler-provided name to a computation of context, event and
    /// optional enclosing params. An action returns a context patch.
    pub fn expr(
        &mut self,
        name: impl Into<String>,
        f: impl Fn(&Value, &Value, Option<&Value>) -> Result<Value, String> + Send + Sync + 'static,
    ) -> &mut Self {
        self.expressions.insert(name.into(), Arc::new(f));
        self
    }

    /// Compute the starting context from this instance's inputs.
    pub fn context(
        &mut self,
        name: impl Into<String>,
        f: impl Fn(Option<&Value>) -> Result<Value, String> + Send + Sync + 'static,
    ) -> &mut Self {
        self.contexts.insert(name.into(), Arc::new(f));
        self
    }

    pub(super) fn registry(&self) -> Result<Registry<Value, Value>, String> {
        let mut registry = Registry::<Value, Value>::new();
        for src in &self.sources {
            let logic = async_logic(Some(src.clone()), None).map_err(|e| e.to_string())?;
            registry.actor(src, Arc::new(logic));
        }
        for (name, f) in &self.guards {
            let f = Arc::clone(f);
            registry.try_guard_with(name, move |args, params| {
                f(args.context, &args.event.to_json(), params)
            });
        }
        for (name, f) in &self.delays {
            let f = Arc::clone(f);
            registry.try_delay(name, move |context, event| f(context, &event.to_json()));
        }
        for (name, f) in &self.expressions {
            let f = Arc::clone(f);
            registry.expr(name, move |args| {
                f(args.context, &args.event.to_json(), args.params).unwrap_or_else(|error| {
                    FAILURE.with(|slot| slot.set(slot.take().or(Some(error))));
                    Value::Object(Default::default())
                })
            });
        }
        for (name, f) in &self.contexts {
            let f = Arc::clone(f);
            registry.context_with(name, move |args| {
                f(args.input).unwrap_or_else(|error| {
                    args.fail(error);
                    Value::Null
                })
            });
        }
        Ok(registry)
    }
}
