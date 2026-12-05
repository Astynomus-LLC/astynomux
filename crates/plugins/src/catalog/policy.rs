use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io,
};

use anyhow::{Context, Result, ensure};
use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};

use super::{MAX_ENTRIES, Package, files};
use crate::api::{Permission, valid_id};

const POLICY: &str = "policy.json";
const PENDING: &str = "policy.pending";
const MODS: &str = "enabled-mods.json";
const MAX_POLICY: usize = 64 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Policy {
    pub enabled: bool,
    pub grants: BTreeSet<Permission>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    fingerprint: String,
    policy: Policy,
}

type Records = BTreeMap<String, Record>;

// There is one policy writer for the entire desktop catalog (host.lock). The
// worker calls us serially. Interior mutability permits discover(&self) to
// durably retire old grants without exposing policy mutation to its callers.
pub(super) struct PolicyStore(RefCell<Records>);

fn read_policy<T: serde::de::DeserializeOwned + Default>(control: &Dir, name: &str) -> Result<T> {
    match files::text(control, name.as_ref(), MAX_POLICY) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("invalid plugin-host/{name}"))
        }
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(T::default())
        }
        Err(e) => Err(e.context(format!("reading plugin-host/{name}"))),
    }
}

// Leftovers from interrupted writes are never read. Both policy domains
// serialize their writes under the same exclusive catalog lock.
fn replace(control: &Dir, name: &str, bytes: &[u8]) -> Result<()> {
    match control.remove_file(PENDING) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    files::write_new(control, PENDING, bytes)?;
    control.rename(PENDING, control, name)?;
    Ok(())
}

/// No declaration, grants, or executable fingerprint: this is solely the
/// user's preference to run a particular editable, permissionless script.
pub(super) struct ModPolicy {
    pub enabled: BTreeSet<String>,
    dirty: bool,
}

impl ModPolicy {
    pub(super) fn open(control: &Dir) -> Result<Self> {
        let enabled: BTreeSet<String> = read_policy(control, MODS)?;
        ensure!(
            enabled.len() <= MAX_ENTRIES && enabled.iter().all(|slug| valid_id(slug)),
            "invalid plugin-host/{MODS}"
        );
        Ok(Self {
            enabled,
            dirty: false,
        })
    }

    fn flush(&mut self, control: &Dir) -> Result<()> {
        if self.dirty {
            ensure!(self.enabled.len() <= MAX_ENTRIES, "too many enabled mods");
            replace(control, MODS, &serde_json::to_vec(&self.enabled)?)?;
            files::sync_dir(control)?;
            self.dirty = false;
        }
        Ok(())
    }

    pub(super) fn reconcile(
        &mut self,
        control: &Dir,
        present: impl Fn(&str) -> bool,
    ) -> Result<()> {
        let before = self.enabled.len();
        self.enabled.retain(|slug| present(slug));
        self.dirty |= self.enabled.len() != before;
        self.flush(control)
    }

    pub(super) fn set(&mut self, control: &Dir, slug: &str, on: bool) -> Result<()> {
        ensure!(valid_id(slug), "invalid mod id");
        self.dirty |= if on {
            self.enabled.insert(slug.to_owned())
        } else {
            self.enabled.remove(slug)
        };
        if let Err(error) = self.flush(control) {
            // Neither a failed enable nor a failed disable permits evaluation.
            // Keep the more restrictive preference until it can be flushed.
            self.enabled.remove(slug);
            return Err(error);
        }
        Ok(())
    }
}

impl PolicyStore {
    pub(super) fn open(control: &Dir) -> Result<Self> {
        let records: Records = read_policy(control, POLICY)?;
        ensure!(
            records.len() <= MAX_ENTRIES
                && records.iter().all(|(id, record)| valid_id(id)
                    && record.fingerprint.len() == 64
                    && record.fingerprint.bytes().all(|c| c.is_ascii_hexdigit())),
            "invalid plugin-host policy records"
        );
        Ok(Self(RefCell::new(records)))
    }

    fn save(&self, control: &Dir, next: Records) -> Result<()> {
        let bytes = serde_json::to_vec(&next)?;
        ensure!(
            next.len() <= MAX_ENTRIES && bytes.len() <= MAX_POLICY,
            "plugin-host policy is too large"
        );
        replace(control, POLICY, &bytes)?;
        *self.0.borrow_mut() = next;
        files::sync_dir(control)?;
        Ok(())
    }

    pub(super) fn get(&self, p: &Package) -> Policy {
        let records = self.0.borrow();
        let Some(record) = records.get(&p.id) else {
            return Policy::default();
        };
        Policy {
            enabled: record.policy.enabled,
            grants: if record.fingerprint == p.fingerprint {
                record
                    .policy
                    .grants
                    .intersection(&p.permissions)
                    .copied()
                    .collect()
            } else {
                BTreeSet::new()
            },
        }
    }

    pub(super) fn update(
        &self,
        control: &Dir,
        p: &Package,
        edit: impl FnOnce(&mut Policy),
    ) -> Result<()> {
        let mut policy = self.get(p);
        edit(&mut policy);
        let records = self.0.borrow();
        if records
            .get(&p.id)
            .is_some_and(|r| r.fingerprint == p.fingerprint && r.policy == policy)
            || (!records.contains_key(&p.id) && policy == Policy::default())
        {
            return Ok(());
        }
        let mut next = records.clone();
        drop(records);
        if policy == Policy::default() {
            next.remove(&p.id);
        } else {
            next.insert(
                p.id.clone(),
                Record {
                    fingerprint: p.fingerprint.clone(),
                    policy,
                },
            );
        }
        self.save(control, next)
    }

    pub(super) fn forget(&self, control: &Dir, id: &str) -> Result<()> {
        if self.0.borrow().contains_key(id) {
            let mut next = self.0.borrow().clone();
            next.remove(id);
            self.save(control, next)?;
        }
        Ok(())
    }

    pub(super) fn reconcile(
        &self,
        control: &Dir,
        packages: &BTreeMap<String, Package>,
    ) -> Result<()> {
        let records = self.0.borrow();
        if records.iter().all(|(id, r)| {
            packages
                .get(id)
                .is_some_and(|p| p.fingerprint == r.fingerprint)
        }) {
            return Ok(());
        }
        let mut next = records.clone();
        drop(records);
        next.retain(|id, r| {
            let Some(p) = packages.get(id) else {
                return false;
            };
            if p.fingerprint != r.fingerprint {
                // Only the enabled preference survives edits. Retiring the old
                // fingerprint on disk is essential: rolling back the JS later
                // must not resurrect an earlier user grant.
                r.fingerprint.clone_from(&p.fingerprint);
                r.policy.grants.clear();
            }
            r.policy.enabled || !r.policy.grants.is_empty()
        });
        self.save(control, next)
    }
}
