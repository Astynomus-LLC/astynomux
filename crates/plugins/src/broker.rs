use crate::api::{Permission, valid_id};
use anyhow::{Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

mod exec;
mod http;
mod store;
#[cfg(test)]
mod tests;

const IO_BYTES: usize = 64 * 1024;
const IO_TIME: Duration = Duration::from_secs(3);

/// The grant snapshot belongs to this instance. Revocation drops the instance;
/// no guest value, entry point, timer or event can extend these capabilities.
pub(crate) struct Broker {
    allowed: BTreeSet<Permission>,
    store: Rc<store::Store>,
}

impl Broker {
    pub(crate) fn new(
        id: &str,
        state_dir: &Path,
        declared: &BTreeSet<Permission>,
        grants: &BTreeSet<Permission>,
    ) -> Result<Self> {
        ensure!(valid_id(id), "invalid plugin id");
        Ok(Self {
            allowed: declared.intersection(grants).copied().collect(),
            store: Rc::new(store::Store::open(state_dir, id, false)?),
        })
    }

    /// Activation owns the commit handle; JS receives only the broker. The
    /// dot in the storage namespace cannot occur in an installed package ID.
    pub(crate) fn for_mod(
        slug: &str,
        state_dir: &Path,
    ) -> Result<(Self, impl FnOnce() -> Result<()> + use<>)> {
        ensure!(valid_id(slug), "invalid mod id");
        let store = Rc::new(store::Store::open(state_dir, &format!("mod.{slug}"), true)?);
        Ok((
            Self {
                allowed: BTreeSet::new(),
                store: Rc::clone(&store),
            },
            move || store.commit(),
        ))
    }

    fn require(&self, permission: Permission) -> Result<()> {
        ensure!(
            self.allowed.contains(&permission),
            "{} permission must be declared and granted",
            permission.as_str()
        );
        Ok(())
    }

    pub(crate) fn invoke(&self, op: &str, input: Value, deadline: Instant) -> Result<Value> {
        let now = Instant::now();
        ensure!(now < deadline, "plugin turn timed out");
        let deadline = deadline.min(now + IO_TIME);
        match op {
            "storage.get" => self.store.get(input),
            "storage.set" => self.store.set(input),
            "network.request" => {
                self.require(Permission::Network)?;
                http::request(input, deadline)
            }
            "exec.run" => {
                self.require(Permission::Exec)?;
                let call = exec::Call::parse(input)?;
                // A native process has OS-user authority; argv filtering cannot
                // make an arbitrary executable a network or filesystem sandbox.
                if !call.offline_git() {
                    self.require(Permission::Network)?;
                }
                call.run(self.store.root(), deadline)
            }
            _ => bail!("unknown broker operation"),
        }
    }
}
