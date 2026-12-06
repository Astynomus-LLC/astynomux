use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail, ensure};
use rquickjs::context::intrinsic;
use rquickjs::{Context, Ctx, Error as JsError, Exception, Function, Persistent, Runtime};
use serde_json::Value;

use crate::Selection;
use crate::api::{API_VERSION, Contributions, View};
use crate::broker::Broker;

const API_JS: &str = include_str!("runtime/api.js");
pub(super) const HEAP_LIMIT: usize = 16 << 20;
pub(super) const STACK_LIMIT: usize = 256 << 10;
pub(super) const JSON_LIMIT: usize = 256 << 10;
pub(super) const JS_TIME: Duration = Duration::from_millis(250);
pub(super) const WALL_TIME: Duration = Duration::from_secs(3);
pub(super) const MAX_CALLS: usize = 256;
pub(super) const MAX_IO: usize = 32;
pub(super) const MAX_REGISTRATIONS: usize = 128;
pub(super) const MAX_HOOKS: usize = 16;
pub(super) const MAX_TIMERS: usize = 16;

type Callback = Persistent<Function<'static>>;

struct Timer {
    interval: Duration,
    next: Instant,
    callback: Callback,
}

#[derive(Default)]
struct State {
    active: bool,
    registrations: usize,
    ui: Arc<Contributions>,
    commands: BTreeMap<String, Callback>,
    renderers: Vec<(String, Callback)>,
    render_failure: Option<String>,
    hooks: Vec<Callback>,
    roster_hooks: Vec<Callback>,
    selection_hooks: Vec<Callback>,
    // None outside a user command. The inner selection is committed only on success.
    command_focus: Option<Selection>,
    timers: Vec<Timer>,
}

fn decode(json: &str) -> Result<Value> {
    ensure!(json.len() <= JSON_LIMIT, "plugin JSON exceeds 256 KiB");
    Ok(serde_json::from_str(json)?)
}

impl State {
    fn change(
        &mut self,
        op: &str,
        id: String,
        title: &str,
        data: &str,
        cb: Option<Callback>,
    ) -> Result<()> {
        if op == "focus" {
            let request = self
                .command_focus
                .as_mut()
                .ok_or_else(|| anyhow!("focusSession requires a user command"))?;
            let decimal = |s: &str| -> Result<u64> {
                ensure!(
                    s.bytes().all(|b| b.is_ascii_digit()),
                    "expected decimal string IDs"
                );
                s.parse().map_err(|_| anyhow!("expected decimal u64 IDs"))
            };
            *request = Some((
                decimal(&id)?,
                (!title.is_empty()).then(|| decimal(title)).transpose()?,
            ));
            return Ok(());
        }
        if let Some(kind) = op.strip_suffix(".set") {
            ensure!(
                kind != "pane" || !self.renderers.iter().any(|(pane, _)| pane == &id),
                "a renderer publishes its pane by returning a tree"
            );
            return Arc::make_mut(&mut self.ui).set(kind, &id, decode(data)?);
        }
        ensure!(
            !self.active,
            "registration is only allowed during initialization"
        );
        ensure!(
            self.registrations < MAX_REGISTRATIONS,
            "too many plugin registrations"
        );
        let callback = || cb.ok_or_else(|| anyhow!("expected a callback function"));
        match op {
            "command" => {
                let callback = callback()?;
                Arc::make_mut(&mut self.ui).register("command", &id, title, Value::Null)?;
                self.commands.insert(id, callback);
            }
            "event" | "roster" | "selection" => {
                ensure!(
                    self.hooks.len() + self.roster_hooks.len() + self.selection_hooks.len()
                        < MAX_HOOKS,
                    "too many event hooks"
                );
                match op {
                    "event" => &mut self.hooks,
                    "roster" => &mut self.roster_hooks,
                    _ => &mut self.selection_hooks,
                }
                .push(callback()?);
            }
            "timer" => {
                ensure!(self.timers.len() < MAX_TIMERS, "too many timers");
                let ms = decode(data)?
                    .as_u64()
                    .filter(|ms| (1000..=2_147_483_647).contains(ms))
                    .ok_or_else(|| {
                        anyhow!("timer interval must be an integer from 1000 to 2147483647 ms")
                    })?;
                let interval = Duration::from_millis(ms);
                self.timers.push(Timer {
                    interval,
                    next: Instant::now() + interval,
                    callback: callback()?,
                });
            }
            "renderer" => {
                let callback = callback()?;
                Arc::make_mut(&mut self.ui).register("renderer", &id, title, Value::Null)?;
                self.renderers.push((id, callback));
            }
            "key" => Arc::make_mut(&mut self.ui).bind(&id, title)?,
            "menu" | "panel" | "pane" | "status" | "theme" | "layout" => {
                Arc::make_mut(&mut self.ui).register(op, &id, title, decode(data)?)?;
            }
            _ => bail!("unknown registration operation"),
        }
        self.registrations += 1;
        Ok(())
    }
}

// Ref-counted by the instance, interrupt handler and native functions; contains no JS roots.
struct Meter {
    js_end: Cell<Instant>,
    wall_end: Cell<Instant>,
    calls: Cell<usize>,
    io: Cell<usize>,
    asynchronous: Cell<bool>,
    rendering: Cell<bool>,
}

impl Meter {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            js_end: Cell::new(now + JS_TIME),
            wall_end: Cell::new(now + WALL_TIME),
            calls: Cell::new(0),
            io: Cell::new(0),
            asynchronous: Cell::new(false),
            rendering: Cell::new(false),
        }
    }

    fn start(&self, js_budget: Duration) {
        let now = Instant::now();
        self.js_end.set(now + js_budget);
        self.wall_end.set(now + WALL_TIME);
        self.calls.set(0);
        self.io.set(0);
    }

    fn failure(&self) -> Option<&'static str> {
        if self.asynchronous.get() {
            return Some("asynchronous plugin work is not supported");
        }
        let now = Instant::now();
        if now >= self.js_end.get() || now >= self.wall_end.get() {
            return Some("plugin execution deadline exceeded");
        }
        if self.calls.get() > MAX_CALLS || self.io.get() > MAX_IO {
            return Some("plugin native call budget exceeded");
        }
        None
    }

    fn check(&self) -> Result<()> {
        match self.failure() {
            Some(error) => Err(anyhow!(error)),
            None => Ok(()),
        }
    }

    fn charge(&self, io: bool) -> Result<()> {
        self.check()?;
        self.calls.set(self.calls.get() + 1);
        if io {
            self.io.set(self.io.get() + 1);
        }
        ensure!(
            !self.rendering.get(),
            "host calls are not allowed in renderers"
        );
        self.check()
    }
}

// Only Instance owns callback roots; native functions hold a Weak<State> so a guest
// closure retaining api cannot form a Rust/QuickJS reference cycle. Field order drops
// all Persistent values before the context (which owns the runtime).
pub(crate) struct Instance {
    state: Rc<RefCell<State>>,
    describe: Callback,
    meter: Rc<Meter>,
    context: Context,
    source_path: std::path::PathBuf,
}

fn install<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<State>>,
    meter: &Rc<Meter>,
    broker: Broker,
) -> rquickjs::Result<Callback> {
    let state = Rc::downgrade(state);
    let changes = meter.clone();
    let change = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              op: String,
              id: String,
              title: String,
              data: String,
              cb: Option<Callback>| {
            let result = changes.charge(false).and_then(|()| {
                let state = state
                    .upgrade()
                    .ok_or_else(|| anyhow!("instance unloaded"))?;
                state.borrow_mut().change(&op, id, &title, &data, cb)
            });
            result.map_err(|e| Exception::throw_type(&ctx, &e.to_string()))
        },
    )?;
    let io_meter = meter.clone();
    let io = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, op: String, data: String| {
            let result = (|| -> Result<String> {
                io_meter.charge(true)?;
                let input = decode(&data)?;
                io_meter.check()?;
                let start = Instant::now();
                let result = broker.invoke(&op, input, io_meter.wall_end.get());
                // Broker operations use the same absolute wall deadline. Only time spent
                // in the broker is excluded from the shorter JS execution budget.
                io_meter.js_end.set(io_meter.js_end.get() + start.elapsed());
                io_meter.check()?;
                Ok(serde_json::to_string(&result?)?)
            })();
            result.map_err(|e| Exception::throw_type(&ctx, &e.to_string()))
        },
    )?;
    let init: Function = ctx.eval(API_JS)?;
    let describe = init.call((change, io, API_VERSION))?;
    ctx.eval::<(), _>("const api = globalThis.api; delete globalThis.api;")?;
    Ok(describe)
}

/// Run only our bootstrap (no guest source or broker) to describe its installed API.
pub(super) fn api_methods() -> Result<String> {
    let rt = Runtime::new()?;
    let context = Context::custom::<(intrinsic::Eval, intrinsic::Json, intrinsic::MapSet)>(&rt)?;
    context.with(|ctx| {
        let init: Function = ctx.eval(API_JS)?;
        Ok(init.call((rquickjs::Null, rquickjs::Null, API_VERSION, true))?)
    })
}

// The check compiler and the active VM have identical parser features, strict
// global script semantics and resource limits. Neither has a module loader.
pub(crate) fn guest_context() -> rquickjs::Result<(Runtime, Context)> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(HEAP_LIMIT);
    rt.set_max_stack_size(STACK_LIMIT);
    // No standard IO, shared memory/Atomics.wait, WeakRef finalizers or Proxy.
    let context = Context::custom::<(
        intrinsic::Eval,
        intrinsic::Json,
        intrinsic::MapSet,
        intrinsic::RegExpCompiler,
        intrinsic::RegExp,
        intrinsic::Promise,
    )>(&rt)?;
    Ok((rt, context))
}

impl Instance {
    pub(crate) fn load(path: &std::path::Path, source: &str, broker: Broker) -> Result<Self> {
        let (rt, context) = guest_context()?;
        let meter = Rc::new(Meter::new());
        let interrupt = meter.clone();
        rt.set_interrupt_handler(Some(Box::new(move || interrupt.failure().is_some())));
        let promises = meter.clone();
        rt.set_promise_hook(Some(Box::new(move |_, _, _, _| {
            promises.asynchronous.set(true)
        })));
        let state = Rc::new(RefCell::new(State::default()));
        let describe = context.with(|ctx| install(&ctx, &state, &meter, broker))?;
        let instance = Self {
            state,
            describe,
            meter,
            context,
            source_path: path.to_owned(),
        };
        let mut options = rquickjs::context::EvalOptions::default();
        options.filename = Some("astynomux-guest".into());
        instance.turn(|ctx| ctx.eval_with_options::<(), _>(source, options))?;
        {
            let mut state = instance.state.borrow_mut();
            state.ui.validate()?;
            state.active = true;
        }
        instance.render_panes();
        Ok(instance)
    }

    fn turn<T>(&self, run: impl for<'js> FnOnce(&Ctx<'js>) -> rquickjs::Result<T>) -> Result<T> {
        self.budgeted_turn(JS_TIME, run)
    }

    fn budgeted_turn<T>(
        &self,
        budget: Duration,
        run: impl for<'js> FnOnce(&Ctx<'js>) -> rquickjs::Result<T>,
    ) -> Result<T> {
        self.meter.start(budget);
        self.meter.check()?;
        let pending_before = self.context.runtime().is_job_pending();
        let result = self.context.with(|ctx| {
            let result = run(&ctx);
            if let Err(JsError::Exception) = &result {
                let thrown = ctx.catch();
                self.meter.check()?;
                let describe = self.describe.clone().restore(&ctx)?;
                let message = describe.call::<_, String>((thrown,)).unwrap_or_else(|_| {
                    ctx.catch();
                    "plugin threw an exception".into()
                });
                // The JS reporter bounds the data and never invokes guest getters. Strip
                // control characters so an error can be displayed on one line in the shell.
                let (stack, message) = message.split_once('\0').unwrap_or(("", &message));
                let line = stack
                    .lines()
                    .find_map(|frame| {
                        let (_, suffix) = frame.split_once("astynomux-guest:")?;
                        suffix
                            .split(|c: char| !c.is_ascii_digit())
                            .next()?
                            .parse::<usize>()
                            .ok()
                    })
                    .unwrap_or(1);
                let message: String = message
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                bail!(
                    "{}:{line}: plugin error: {message}",
                    self.source_path.display()
                );
            }
            Ok(result?)
        });
        // A renderer may have left quarantined jobs. We never drain them, including
        // on subsequent turns. New promises/imports are detected by the promise hook.
        if !pending_before && self.context.runtime().is_job_pending() {
            self.meter.asynchronous.set(true);
        }
        self.meter.check()?;
        result
    }

    /// Run on the instance's serial worker. No JS or partial trees escape to a reader.
    fn render_panes(&self) {
        let count = self.state.borrow().renderers.len();
        if count == 0 {
            return;
        }
        // Reserve an independent slice for each pane. A loop in one cannot consume
        // a sibling's slice or turn one refresh into N full execution deadlines.
        let budget = JS_TIME / count as u32;
        self.meter.rendering.set(true);
        for i in 0..count {
            let callback = {
                let state = self.state.borrow();
                let (id, callback) = &state.renderers[i];
                if matches!(state.ui.panes[id].view, View::RenderError { .. }) {
                    continue;
                }
                callback.clone()
            };
            let json =
                self.budgeted_turn(budget, |ctx| callback.restore(ctx)?.call::<_, String>(()));
            self.meter.asynchronous.set(false);

            let mut state = self.state.borrow_mut();
            let State {
                renderers,
                ui,
                render_failure,
                ..
            } = &mut *state;
            let id = &renderers[i].0;
            let view = json
                .and_then(|json| View::from_value(decode(&json)?, Some(&ui.commands)))
                .unwrap_or_else(|error| View::RenderError {
                    message: error
                        .to_string()
                        .chars()
                        .take(256)
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect(),
                });
            if let View::RenderError { message } = &view {
                *render_failure = Some(format!("Pane '{id}' failed to render: {message}"));
            }
            if ui.panes[id].view != view {
                Arc::make_mut(ui).panes.get_mut(id).unwrap().view = view;
            }
        }
        self.meter.rendering.set(false);
    }

    pub(crate) fn take_render_failure(&self) -> Option<String> {
        self.state.borrow_mut().render_failure.take()
    }

    pub(crate) fn contributions(&self) -> Arc<Contributions> {
        self.state.borrow().ui.clone()
    }

    pub(crate) fn set_keys(&mut self, keys: BTreeMap<String, String>) {
        let mut state = self.state.borrow_mut();
        if state.ui.keys != keys {
            Arc::make_mut(&mut state.ui).keys = keys;
        }
    }

    pub(crate) fn invoke(&mut self, command: &str, args: &Value) -> Result<(Value, Selection)> {
        let callback = self
            .state
            .borrow()
            .commands
            .get(command)
            .cloned()
            .ok_or_else(|| anyhow!("unknown plugin command"))?;
        self.state.borrow_mut().command_focus = Some(None);
        let json = self.turn(|ctx| {
            let arg = ctx.json_parse(args.to_string())?;
            callback.restore(ctx)?.call::<_, String>((arg,))
        });
        let focus = self.state.borrow_mut().command_focus.take().unwrap();
        let value = decode(&json?)?;
        self.render_panes();
        Ok((value, focus))
    }

    pub(crate) fn has_hooks(&self) -> bool {
        !self.state.borrow().hooks.is_empty()
    }

    pub(crate) fn has_roster_hooks(&self) -> bool {
        !self.state.borrow().roster_hooks.is_empty()
    }

    pub(crate) fn has_selection_hooks(&self) -> bool {
        !self.state.borrow().selection_hooks.is_empty()
    }

    pub(crate) fn selection(&mut self, selection: Selection) -> Result<()> {
        let session = selection.map(|(s, _)| s.to_string());
        let pane = selection.and_then(|(_, p)| p).map(|p| p.to_string());
        self.dispatch_hooks(&serde_json::json!([session, pane]), |s| &s.selection_hooks)
    }

    pub(crate) fn event(&mut self, frame: &Value) -> Result<()> {
        self.dispatch_hooks(frame, |s| &s.hooks)
    }

    pub(crate) fn roster(&mut self, rows: &Value) -> Result<()> {
        self.dispatch_hooks(rows, |s| &s.roster_hooks)
    }

    fn dispatch_hooks(&mut self, frame: &Value, hooks: fn(&State) -> &[Callback]) -> Result<()> {
        let count = hooks(&self.state.borrow()).len();
        if count == 0 {
            return Ok(());
        }
        self.turn(|ctx| {
            let data = frame.to_string();
            for i in 0..count {
                let callback = hooks(&self.state.borrow())[i].clone().restore(ctx)?;
                // Mutating a frame in one subscriber cannot change the next subscriber's input.
                callback.call::<_, ()>((ctx.json_parse(data.as_bytes())?,))?;
            }
            Ok(())
        })?;
        self.render_panes();
        Ok(())
    }

    pub(crate) fn next_tick(&self) -> Option<Instant> {
        self.state.borrow().timers.iter().map(|t| t.next).min()
    }

    pub(crate) fn tick(&mut self, now: Instant) -> Result<()> {
        let ran = self.turn(|ctx| {
            let mut ran = false;
            let count = self.state.borrow().timers.len();
            for i in 0..count {
                let callback = {
                    let state = self.state.borrow();
                    let timer = &state.timers[i];
                    if timer.next > now {
                        continue;
                    }
                    timer.callback.clone().restore(ctx)?
                };
                ran = true;
                let result = callback.call::<_, ()>(());
                let mut state = self.state.borrow_mut();
                let timer = &mut state.timers[i];
                timer.next = now.max(Instant::now()) + timer.interval;
                result?;
            }
            Ok(ran)
        })?;
        if ran {
            self.render_panes();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
