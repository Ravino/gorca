// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin engine and one plugin instance (a wasmtime `Store`).
//!
//! * Engine: fuel on, **epoch off** (ADR-0026 §2.5.2), Component Model, bounded wasm stack.
//!   With `portable` the engine is built with `Config::target(<host triple>)`, which yields the
//!   plain CPU baseline without `unsafe` (ADR-0027 CD-W4).
//! * Instance: per-call fuel grant, `ResourceLimiter`, hostcall fuel so an oversize string or
//!   list is refused before it is copied, no WASI beyond traps.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{CallHook, Config, Engine, Store, Trap};

use crate::handles::HandleMinter;
use crate::host::bindings::{RulesHost, RulesHostPre};
use crate::host::{Effect, HostState, Kill};
use crate::limits::{FuelGrant, HOSTCALL_LIFT_CAP, MemoryLimits, PluginLimiter};
use crate::slot::FaultKind;
use crate::trust::{Perms, TrustTier};
use crate::view::ModelView;

/// Engine options.
#[derive(Debug, Clone, Copy, Default)]
pub struct EngineOptions {
    /// `GORCA_CPU_DISABLE=all`: compile for the baseline of the host triple (distinct cache key).
    pub portable: bool,
}

/// Build the plugin engine.
pub fn build_engine(opts: EngineOptions) -> wasmtime::Result<Engine> {
    let mut c = Config::new();
    c.wasm_component_model(true);
    c.consume_fuel(true);
    c.epoch_interruption(false);
    c.max_wasm_stack(512 << 10);
    c.parallel_compilation(true);
    if opts.portable {
        c.target(&format!("{}-unknown-linux-gnu", std::env::consts::ARCH))?;
    }
    Engine::new(&c)
}

/// The interfaces of `wit/gorca-ext-0.12` a component may import (the `app-module` world's
/// imports and the types-only interfaces). A `gorca:` import outside this list is refused as
/// incompatible. Keep in step with `wit/` (a test links the real first-party component).
const PROVIDED_INTERFACES: &[&str] = &[
    "gorca:ext/types@0.12.0",
    "gorca:ext/vtypes@0.12.0",
    "gorca:ext/model@0.12.0",
    "gorca:ext/facts@0.12.0",
    "gorca:ext/output@0.12.0",
    "gorca:ext/actions@0.12.0",
    "gorca:ext/settings@0.12.0",
    "gorca:ext/timers@0.12.0",
    "gorca:ext/requests@0.12.0",
    "gorca:ext/diag@0.12.0",
    "gorca:ext/vactions@0.12.0",
    "gorca:ext/structure@0.12.0",
    "gorca:ext/input@0.12.0",
];

/// The engine and the compiled-component cache: turns verified component bytes into a
/// [`Loaded`]. Counts what it compiles or loads, so a test can show that a package that is not
/// trusted was never parsed by the code generator (ADR-0031 LS-1).
#[derive(Clone)]
pub struct Compiler {
    engine: Engine,
    cache: Option<Arc<crate::cache::CwasmCache>>,
    links: Arc<std::sync::atomic::AtomicU64>,
}

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compiler")
    }
}

impl Compiler {
    /// A compiler for `opts`, with the cache in `cache_dir` when it can be opened (otherwise
    /// every component is compiled; the reason is returned for the caller to log).
    pub fn new(
        opts: EngineOptions,
        cache_dir: Option<&std::path::Path>,
    ) -> wasmtime::Result<(Self, Option<String>)> {
        let engine = build_engine(opts)?;
        let mut note = None;
        let cache = cache_dir.and_then(|d| match crate::cache::CwasmCache::open(d) {
            Ok(c) => Some(Arc::new(c)),
            Err(e) => {
                note = Some(e.to_string());
                None
            }
        });
        Ok((
            Self {
                engine,
                cache,
                links: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            },
            note,
        ))
    }

    /// Compile (through the cache), link and pre-instantiate `wasm`, whose cache key is `digest`
    /// (the package digest, so a changed manifest or catalog is a different entry too).
    /// Blocking: call it off the async executor and off the key path.
    pub fn link(
        &self,
        wasm: &[u8],
        digest: &crate::layout::PackageDigest,
    ) -> Result<Loaded, String> {
        self.links
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Loaded::from_package(&self.engine, self.cache.as_deref(), wasm, &digest.0)
    }

    /// How many components this compiler was asked to link.
    #[must_use]
    pub fn links(&self) -> u64 {
        self.links.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compile and type-check `wasm` against the host's linker without instantiating it, and
    /// bypassing the cache (the ABI check of `gorca plugin check`, ADR-0031 AU-4).
    pub fn check(&self, wasm: &[u8]) -> Result<(), String> {
        let component = Component::new(&self.engine, wasm).map_err(|e| format!("{e:#}"))?;
        Loaded::new(&self.engine, &component)
            .map(|_| ())
            .map_err(|e| format!("{e:#}"))
    }
}

/// A pre-loaded, pre-linked component. Cheap to clone; instantiation takes microseconds.
#[derive(Clone)]
pub struct Loaded {
    engine: Engine,
    pre: RulesHostPre<HostState>,
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Loaded")
    }
}

impl Loaded {
    /// Compile (through the verified cache when there is one), link and pre-instantiate the
    /// component in `wasm`, whose sha256 is `sha256`. Blocking: call it off the async executor.
    pub fn from_package(
        engine: &Engine,
        cache: Option<&crate::cache::CwasmCache>,
        wasm: &[u8],
        sha256: &[u8; 32],
    ) -> Result<Self, String> {
        let component = match cache {
            Some(c) => c.load(engine, wasm, sha256).map_err(|e| e.to_string())?,
            None => Component::new(engine, wasm).map_err(|e| e.to_string())?,
        };
        Self::new(engine, &component).map_err(|e| e.to_string())
    }

    /// Link the host imports and pre-instantiate. Imports outside the WIT world (the WASI the
    /// Rust standard library pulls in) trap on use: a plugin has no ambient capability.
    pub fn new(engine: &Engine, component: &Component) -> wasmtime::Result<Self> {
        // Imports outside the WIT world are trapped below (the WASI a Rust guest pulls in), but a
        // `gorca:` import this host does not provide is an incompatibility, never a trap:
        // a component built for another `gorca:ext` version must be rebuilt (ADR-0031 AU-4/AU-5).
        for (name, _) in component.component_type().imports(engine) {
            if name.starts_with("gorca:") && !PROVIDED_INTERFACES.contains(&name) {
                wasmtime::bail!(
                    "the component imports `{name}`, which this gorca does not provide (it needs a rebuild against this gorca's interface)"
                );
            }
        }
        let mut linker = Linker::<HostState>::new(engine);
        RulesHost::add_to_linker::<HostState, HasSelf<HostState>>(&mut linker, |s| s)?;
        crate::wasi::add(&mut linker, component, engine)?;
        linker.define_unknown_imports_as_traps(component)?;
        let pre = RulesHostPre::new(linker.instantiate_pre(component)?)?;
        Ok(Self {
            engine: engine.clone(),
            pre,
        })
    }
}

/// One dirty node of a batch, by host-side index (the instance mints the handle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyNode {
    /// Host-side index.
    pub index: u32,
    /// Matching `[[watch]]` selector.
    pub watch: u16,
    /// Cause registry code.
    pub cause: u8,
}

/// The read set R of a call (ADR-0026 section 2.6.1): every node the batch named or an import
/// returned or verified.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadSet {
    /// Host-side indices, deduplicated, at most `MAX_READ_SET`.
    pub nodes: Vec<u32>,
    /// More were touched than fit: the token falls back to the scope-wide stamp.
    pub overflow: bool,
}

/// A successful call.
#[derive(Debug)]
pub struct CallDone {
    /// The read set of the call.
    pub reads: ReadSet,
    /// Buffered effects, to be admitted by the writer.
    pub effects: Vec<Effect>,
    /// Wall time of the guest call.
    pub exec: Duration,
    /// Fuel consumed.
    pub fuel_used: u64,
    /// The call took longer than the wall rule allows (§2.5.2).
    pub wall_overrun: bool,
}

/// A faulted call.
#[derive(Debug)]
pub struct CallFault {
    /// Kind.
    pub kind: FaultKind,
    /// Wall time until the fault.
    pub exec: Duration,
}

/// A live instance.
pub struct PluginInstance {
    store: Store<HostState>,
    bindings: RulesHost,
    /// Instance serial (a rebuilt instance has a new key and a new serial).
    pub serial: u64,
}

impl std::fmt::Debug for PluginInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginInstance")
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

impl PluginInstance {
    /// Instantiate with a fresh handle key.
    pub fn new(
        loaded: &Loaded,
        serial: u64,
        grants: Perms,
        tier: TrustTier,
        memory_mib: u32,
        view: Arc<dyn ModelView>,
        key_chords: Vec<(u32, u8)>,
    ) -> Result<Self, FaultKind> {
        let minter = HandleMinter::new(serial).map_err(|_| FaultKind::Instantiate)?;
        let state = HostState::new(
            grants,
            tier,
            minter,
            view,
            PluginLimiter::new(MemoryLimits::for_mib(memory_mib)),
            key_chords,
        );
        let mut store = Store::new(&loaded.engine, state);
        store.limiter(|s| &mut s.limiter);
        store.set_hostcall_fuel(HOSTCALL_LIFT_CAP);
        // Imports charge fuel before they work; the charge is applied to the store's fuel when
        // control returns to the guest, so guest code and host work draw on one grant.
        store.call_hook(|mut ctx, kind| {
            if gorca_rt::stage::enabled() {
                // Diagnostic only (benchmarks): time spent inside host imports.
                let now = gorca_rt::process::monotonic_ns();
                let st = ctx.data_mut();
                match kind {
                    CallHook::CallingHost => st.probe_t = now,
                    CallHook::ReturningFromHost => {
                        st.probe_ns += now.saturating_sub(st.probe_t);
                        st.probe_n += 1;
                    }
                    CallHook::CallingWasm | CallHook::ReturningFromWasm => {}
                }
            }
            if matches!(kind, CallHook::ReturningFromHost) {
                let p = std::mem::take(&mut ctx.data_mut().pending_fuel);
                if p > 0 {
                    let left = ctx.get_fuel()?;
                    ctx.set_fuel(left.saturating_sub(p))?;
                }
            }
            Ok(())
        });
        // Instantiation runs guest start code: give it a bounded grant too.
        store
            .set_fuel(
                FuelGrant::for_time(
                    crate::limits::B1_BACKGROUND,
                    crate::limits::KAPPA_PROVISIONAL,
                )
                .units,
            )
            .map_err(|_| FaultKind::Instantiate)?;
        let bindings = loaded.pre.instantiate(&mut store).map_err(|e| {
            tracing::warn!(error = %e, "plugin instantiate failed");
            FaultKind::Instantiate
        })?;
        Ok(Self {
            store,
            bindings,
            serial,
        })
    }

    /// Lifetime counters of this instance.
    #[must_use]
    pub fn counters(&self) -> crate::host::Counters {
        self.store.data().counters.clone()
    }

    /// Mint the guest handle of a host-side index.
    #[must_use]
    pub fn mint(&self, index: u32, generation: u16) -> u64 {
        self.store.data().minter.mint(index, generation)
    }

    /// Run `rules.derive` under `grant`. Effects are returned only on a clean return with no
    /// malformed effect; otherwise the call is a fault and nothing is kept (atomic, B-6).
    pub fn derive(
        &mut self,
        interactive: bool,
        epoch: u64,
        batch: &[DirtyNode],
        view: &Arc<dyn ModelView>,
        grant: FuelGrant,
    ) -> Result<CallDone, CallFault> {
        use crate::host::bindings::exports::gorca::ext::rules::{Dirty, RuleCtx};
        self.store.data_mut().begin_call(Arc::clone(view), grant);
        let tier = self.store.data().tier;
        let mut scope_denied = 0u64;
        let dirty: Vec<Dirty> = batch
            .iter()
            .filter(|d| {
                // The match path: a third-party plugin is never called for a node of a system
                // scope (SS-1..SS-4), whatever its selector says.
                let ok = crate::trust::selector_may_match(tier, view.system_scope(d.index));
                scope_denied += u64::from(!ok);
                ok
            })
            .filter_map(|d| {
                view.generation(d.index).map(|g| Dirty {
                    node: self.store.data().minter.mint(d.index, g),
                    watch: d.watch,
                    cause: d.cause,
                })
            })
            .collect();
        self.store.data_mut().counters.scope_denied += scope_denied;
        for d in batch {
            self.store.data_mut().note_read(d.index);
        }
        if dirty.is_empty() {
            return Ok(CallDone {
                reads: ReadSet::default(),
                effects: Vec::new(),
                exec: Duration::ZERO,
                fuel_used: 0,
                wall_overrun: false,
            });
        }
        let ctx = RuleCtx { epoch, interactive };
        if self.store.set_fuel(grant.units).is_err() {
            return Err(CallFault {
                kind: FaultKind::Instantiate,
                exec: Duration::ZERO,
            });
        }
        gorca_rt::stage::mark_here(gorca_rt::stage::id::K_G0);
        let t0 = Instant::now();
        // The CPU clock was read by `begin_call` a few microseconds ago: one syscall less.
        let cpu0 = self.store.data().cpu_start;
        let r = self
            .bindings
            .gorca_ext_rules()
            .call_derive(&mut self.store, ctx, &dirty);
        let exec = t0.elapsed();
        gorca_rt::stage::mark_here(gorca_rt::stage::id::K_G1);
        if gorca_rt::stage::enabled() {
            let st = self.store.data_mut();
            let (ns, n) = (
                std::mem::take(&mut st.probe_ns),
                std::mem::take(&mut st.probe_n),
            );
            gorca_rt::stage::value_here(gorca_rt::stage::id::K_HOSTNS, ns.max(1));
            gorca_rt::stage::value_here(gorca_rt::stage::id::K_NHOST, n.max(1));
        }
        // The overrun rule counts CPU time of the plugin thread: a call the host descheduled for
        // a while is not an overrun (it would strike healthy plugins on a loaded desktop).
        let cpu = gorca_rt::sched::thread_cpu_time().saturating_sub(cpu0);
        let left = self.store.get_fuel().unwrap_or(0);
        let fuel_used = grant.units.saturating_sub(left);
        match r {
            Ok(()) => {
                let st = self.store.data_mut();
                if st.malformed {
                    return Err(CallFault {
                        kind: FaultKind::Malformed,
                        exec,
                    });
                }
                Ok(CallDone {
                    reads: ReadSet {
                        nodes: std::mem::take(&mut st.reads),
                        overflow: st.reads_overflow,
                    },
                    effects: std::mem::take(&mut st.effects),
                    exec,
                    fuel_used,
                    wall_overrun: grant.is_wall_overrun(cpu),
                })
            }
            Err(e) => Err(CallFault {
                kind: self.classify(&e),
                exec,
            }),
        }
    }

    fn classify(&self, e: &wasmtime::Error) -> FaultKind {
        let st = self.store.data();
        if e.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
            FaultKind::OutOfFuel
        } else if let Some(k) = st.kill {
            match k {
                Kill::Budget => FaultKind::OutOfFuel,
                Kill::Watchdog => FaultKind::Watchdog,
                Kill::Forgery => FaultKind::Malformed,
            }
        } else if st.limiter.denied {
            FaultKind::MemoryDenied
        } else if st.malformed || is_hostcall_fuel(e) {
            // Includes a lift refused by the hostcall fuel: oversize, refused before the copy.
            FaultKind::Malformed
        } else {
            FaultKind::Trap
        }
    }
}

/// wasmtime reports an exhausted per-call lift budget as a plain error with this text
/// ("too much data is being copied between the host and the guest: fuel allocated for hostcalls
/// has been exhausted"); there is no typed variant in 49.0.3. A test pins it.
fn is_hostcall_fuel(e: &wasmtime::Error) -> bool {
    e.root_cause()
        .to_string()
        .contains("fuel allocated for hostcalls")
}
