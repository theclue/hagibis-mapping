//! Bounded ownership table for agent connections.
//!
//! Admission owns a `Pending` handle.  Only an exact promotion can move that
//! handle to `Established`; the table never performs cancellation or release.
//!
//! Capacity is split in two: an entry holding only a *pending* (pre-hello,
//! still unauthenticated) owner is recyclable by a different uid, while an
//! entry with an *established* owner is never evicted. A new uid is refused
//! (`Admit::Full`) only when every entry is established — so pending squatters
//! can never lock out the real console agent.

#[derive(Debug, PartialEq, Eq)]
pub enum Admit<Conn> {
    Accepted {
        index: usize,
        replaced: Option<Conn>,
    },
    RejectedLowUid,
    Full,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Admission<Conn> {
    pub index: usize,
    pub generation: u64,
    pub replaced_pending: Option<Conn>,
    pub identity: Option<crate::daemon::auth::PeerAdmissionIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotInfo {
    pub uid: u32,
    pub pending: bool,
    pub established: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExactError {
    NotFound,
    Stale,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Expired<Conn> {
    pub index: usize,
    pub generation: u64,
    pub conn: Conn,
}

#[derive(Debug)]
struct Owned<Conn> {
    conn: Conn,
    generation: u64,
    identity: Option<crate::daemon::auth::PeerAdmissionIdentity>,
}

#[derive(Debug)]
struct Entry<Conn> {
    uid: u32,
    pending: Option<Owned<Conn>>,
    established: Option<Owned<Conn>>,
    pending_expires_at: Option<u64>,
}

pub struct SlotTable<Conn> {
    min_uid: u32,
    next_generation: u64,
    entries: Vec<Option<Entry<Conn>>>,
}

impl<Conn> SlotTable<Conn> {
    pub fn new(cap: usize, min_uid: u32) -> Self {
        Self {
            min_uid,
            next_generation: 0,
            entries: (0..cap).map(|_| None).collect(),
        }
    }

    fn generation(&mut self) -> u64 {
        // Saturating: u64 exhaustion is theoretical; capping beats panicking in
        // a root daemon (a repeated MAX generation is still exact-matched).
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }

    /// Create a pending owner. A reconnect may replace only pending ownership.
    #[cfg(test)]
    pub fn admit_pending(&mut self, uid: u32, conn: Conn) -> Result<Admission<Conn>, Admit<Conn>> {
        self.admit_pending_until(uid, conn, None)
    }

    #[cfg(test)]
    pub fn admit_pending_until(
        &mut self,
        uid: u32,
        conn: Conn,
        expires_at: Option<u64>,
    ) -> Result<Admission<Conn>, Admit<Conn>> {
        self.admit_pending_identity_until(uid, conn, expires_at, None)
    }

    pub fn admit_pending_identity_until(
        &mut self,
        uid: u32,
        conn: Conn,
        expires_at: Option<u64>,
        identity: Option<crate::daemon::auth::PeerAdmissionIdentity>,
    ) -> Result<Admission<Conn>, Admit<Conn>> {
        if uid < self.min_uid {
            return Err(Admit::RejectedLowUid);
        }
        let generation = self.generation();
        if let Some(index) = self.index_of(uid) {
            let entry = self.entries[index].as_mut().unwrap();
            let replaced_pending = entry
                .pending
                .replace(Owned {
                    conn,
                    generation,
                    identity,
                })
                .map(|o| o.conn);
            entry.pending_expires_at = expires_at;
            return Ok(Admission {
                index,
                generation,
                replaced_pending,
                identity,
            });
        }
        // New uid: take a free entry, else recycle a pending-only entry.
        // Pending-only owners are pre-hello and unauthenticated, so replacing
        // them is safe (the caller cancels the old conn via `replaced_pending`);
        // entries with an established owner are never evicted — if every entry
        // is established the table is full and the newcomer is rejected.
        let recycled = self
            .entries
            .iter()
            .position(|e| e.as_ref().is_some_and(|x| x.established.is_none()));
        let Some(index) = self.entries.iter().position(Option::is_none).or(recycled) else {
            return Err(Admit::Full);
        };
        let replaced_pending = match self.entries[index].as_mut() {
            Some(entry) => {
                let old = entry.pending.take().map(|o| o.conn);
                entry.pending_expires_at = None;
                old
            }
            None => None,
        };
        self.entries[index] = Some(Entry {
            uid,
            pending: Some(Owned {
                conn,
                generation,
                identity,
            }),
            established: None,
            pending_expires_at: expires_at,
        });
        Ok(Admission {
            index,
            generation,
            replaced_pending,
            identity,
        })
    }

    /// Compatibility adapter for callers that only need the slot index.
    #[cfg(test)]
    pub fn admit(&mut self, uid: u32, conn: Conn) -> Admit<Conn> {
        match self.admit_pending(uid, conn) {
            Ok(a) => {
                // The old API represented admission as an already-live slot;
                // keep that behavior while the explicit API above remains pending.
                let entry = self.entries[a.index].as_mut().unwrap();
                let pending = entry.pending.take().unwrap();
                entry.pending_expires_at = None;
                let replaced_established = entry.established.replace(pending).map(|o| o.conn);
                Admit::Accepted {
                    index: a.index,
                    replaced: a.replaced_pending.or(replaced_established),
                }
            }
            Err(e) => e,
        }
    }

    /// Atomically promote an exact pending callback. The returned owner is the
    /// previous established owner, if any, for cancellation outside the lock.
    #[cfg(test)]
    pub fn promote(
        &mut self,
        index: usize,
        uid: u32,
        generation: u64,
        callback_conn: &Conn,
    ) -> Result<Option<Conn>, ExactError>
    where
        Conn: PartialEq,
    {
        self.promote_with_identity(index, uid, generation, callback_conn, None)
    }

    pub fn promote_with_identity(
        &mut self,
        index: usize,
        uid: u32,
        generation: u64,
        callback_conn: &Conn,
        identity: Option<&crate::daemon::auth::PeerAdmissionIdentity>,
    ) -> Result<Option<Conn>, ExactError>
    where
        Conn: PartialEq,
    {
        let entry = self
            .entries
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(ExactError::NotFound)?;
        if entry.uid != uid {
            return Err(ExactError::Stale);
        }
        let pending = entry.pending.as_ref().ok_or(ExactError::Stale)?;
        if pending.generation != generation
            || &pending.conn != callback_conn
            || (identity.is_some() && pending.identity.as_ref() != identity)
        {
            return Err(ExactError::Stale);
        }
        let pending = entry.pending.take().unwrap();
        entry.pending_expires_at = None;
        Ok(entry.established.replace(pending).map(|old| old.conn))
    }

    /// Remove only the owner identified by both connection identity and generation.
    pub fn remove_exact(
        &mut self,
        index: usize,
        uid: u32,
        generation: u64,
        callback_conn: &Conn,
    ) -> Result<Conn, ExactError>
    where
        Conn: PartialEq,
    {
        let result = {
            let entry = self
                .entries
                .get_mut(index)
                .and_then(Option::as_mut)
                .ok_or(ExactError::NotFound)?;
            if entry.uid != uid {
                return Err(ExactError::Stale);
            }
            if entry
                .pending
                .as_ref()
                .is_some_and(|o| o.generation == generation && &o.conn == callback_conn)
            {
                entry.pending_expires_at = None;
                Ok(entry.pending.take().unwrap().conn)
            } else if entry
                .established
                .as_ref()
                .is_some_and(|o| o.generation == generation && &o.conn == callback_conn)
            {
                Ok(entry.established.take().unwrap().conn)
            } else {
                Err(ExactError::Stale)
            }
        }?;
        self.compact_empty();
        Ok(result)
    }

    /// Expire pending owners only; established ownership is never evicted.
    pub fn expire_pending(&mut self, now: u64) -> Vec<Expired<Conn>> {
        let mut expired = Vec::new();
        for (index, entry) in self
            .entries
            .iter_mut()
            .enumerate()
            .filter_map(|(index, entry)| entry.as_mut().map(|entry| (index, entry)))
        {
            if entry.pending_expires_at.is_some_and(|at| at <= now) {
                entry.pending_expires_at = None;
                if let Some(owner) = entry.pending.take() {
                    expired.push(Expired {
                        index,
                        generation: owner.generation,
                        conn: owner.conn,
                    });
                }
            }
        }
        self.compact_empty();
        expired
    }

    fn compact_empty(&mut self) {
        for entry in &mut self.entries {
            if entry
                .as_ref()
                .is_some_and(|e| e.pending.is_none() && e.established.is_none())
            {
                *entry = None;
            }
        }
    }

    pub fn index_of(&self, uid: u32) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.as_ref().is_some_and(|x| x.uid == uid))
    }
    pub fn generation_of(&self, index: usize) -> Option<u64> {
        self.entries
            .get(index)?
            .as_ref()?
            .pending
            .as_ref()
            .map(|o| o.generation)
            .or_else(|| {
                self.entries[index]
                    .as_ref()?
                    .established
                    .as_ref()
                    .map(|o| o.generation)
            })
    }
    pub fn is_connected(&self, uid: u32) -> bool {
        self.entries.iter().any(|e| {
            e.as_ref()
                .is_some_and(|x| x.uid == uid && x.established.is_some())
        })
    }
    pub fn conn_for_uid(&self, uid: u32) -> Option<&Conn> {
        self.entries.iter().find_map(|e| {
            e.as_ref()
                .filter(|x| x.uid == uid)
                .and_then(|x| x.established.as_ref().map(|o| &o.conn))
        })
    }
    pub fn established_conn_of(&self, index: usize) -> Option<&Conn> {
        self.entries
            .get(index)?
            .as_ref()?
            .established
            .as_ref()
            .map(|o| &o.conn)
    }
    /// The admission-time identity of the established owner (copied out for
    /// per-RPC re-validation in the daemon).
    pub fn established_identity_of(
        &self,
        index: usize,
    ) -> Option<&crate::daemon::auth::PeerAdmissionIdentity> {
        self.entries
            .get(index)?
            .as_ref()?
            .established
            .as_ref()?
            .identity
            .as_ref()
    }
    pub fn pending_conn_of(&self, index: usize) -> Option<&Conn> {
        self.entries
            .get(index)?
            .as_ref()?
            .pending
            .as_ref()
            .map(|o| &o.conn)
    }

    pub fn pending_identity_of(
        &self,
        index: usize,
    ) -> Option<&crate::daemon::auth::PeerAdmissionIdentity> {
        self.entries
            .get(index)?
            .as_ref()?
            .pending
            .as_ref()?
            .identity
            .as_ref()
    }

    pub fn pending_owner_matches(
        &self,
        index: usize,
        uid: u32,
        generation: u64,
        callback_conn: &Conn,
    ) -> bool
    where
        Conn: PartialEq,
    {
        self.entries
            .get(index)
            .and_then(Option::as_ref)
            .is_some_and(|entry| {
                entry.uid == uid
                    && entry.pending.as_ref().is_some_and(|owner| {
                        owner.generation == generation && &owner.conn == callback_conn
                    })
            })
    }
    pub fn uid_of(&self, index: usize) -> Option<u32> {
        self.entries.get(index)?.as_ref().map(|e| e.uid)
    }
    pub fn conn_of(&self, index: usize) -> Option<&Conn> {
        self.established_conn_of(index)
            .or_else(|| self.pending_conn_of(index))
    }
    pub fn established(&self, index: usize) -> bool {
        self.entries
            .get(index)
            .and_then(Option::as_ref)
            .is_some_and(|e| e.established.is_some())
    }
    #[cfg(test)]
    pub fn pending_len(&self) -> usize {
        self.entries
            .iter()
            .filter_map(Option::as_ref)
            .filter(|e| e.pending.is_some())
            .count()
    }

    /// Legacy removal; new callbacks must use `remove_exact`.
    #[cfg(test)]
    pub fn remove(&mut self, index: usize) -> Option<Conn> {
        let entry = self.entries.get_mut(index)?.as_mut()?;
        let result = entry
            .pending
            .take()
            .or_else(|| entry.established.take())
            .map(|o| o.conn);
        self.compact_empty();
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XpcConn(pub *mut std::ffi::c_void);
unsafe impl Send for XpcConn {}
unsafe impl Sync for XpcConn {}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(cap: usize) -> SlotTable<u32> {
        SlotTable::new(cap, 500)
    }

    #[test]
    fn pending_is_not_live_and_promotes_exactly() {
        let mut t = t(1);
        let a = t.admit_pending(501, 10).unwrap();
        assert!(!t.is_connected(501));
        assert_eq!(t.conn_for_uid(501), None);
        assert_eq!(t.promote(a.index, 501, a.generation, &10), Ok(None));
        assert!(t.is_connected(501));
        assert_eq!(
            t.promote(a.index, 501, a.generation, &10),
            Err(ExactError::Stale)
        );
    }

    #[test]
    fn pending_replacement_never_evicts_established() {
        let mut t = t(1);
        let a = t.admit_pending(501, 10).unwrap();
        t.promote(a.index, 501, a.generation, &10).unwrap();
        let b = t.admit_pending(501, 20).unwrap();
        assert_eq!(b.replaced_pending, None);
        assert_eq!(t.conn_for_uid(501), Some(&10));
        assert_eq!(t.promote(b.index, 501, b.generation, &20), Ok(Some(10)));
        assert_eq!(t.conn_for_uid(501), Some(&20));
    }

    #[test]
    fn established_callback_cannot_promote_a_pending_replacement() {
        let mut t = t(1);
        let a = t.admit_pending(501, 10).unwrap();
        t.promote(a.index, 501, a.generation, &10).unwrap();
        let b = t.admit_pending(501, 20).unwrap();

        assert!(!t.pending_owner_matches(b.index, 501, b.generation, &10));
        assert_eq!(
            t.promote(b.index, 501, b.generation, &10),
            Err(ExactError::Stale)
        );
        assert_eq!(t.conn_for_uid(501), Some(&10));
        assert_eq!(t.promote(b.index, 501, b.generation, &20), Ok(Some(10)));
    }

    #[test]
    fn stale_generation_cannot_promote_current_pending_owner() {
        let mut t = t(1);
        let a = t.admit_pending(501, 10).unwrap();
        let b = t.admit_pending(501, 20).unwrap();

        assert!(!t.pending_owner_matches(b.index, 501, a.generation, &20));
        assert_eq!(
            t.promote(b.index, 501, a.generation, &20),
            Err(ExactError::Stale)
        );
        assert_eq!(t.promote(b.index, 501, b.generation, &20), Ok(None));
    }

    #[test]
    fn duplicate_current_established_owner_is_not_pending() {
        let mut t = t(1);
        let a = t.admit_pending(501, 10).unwrap();
        t.promote(a.index, 501, a.generation, &10).unwrap();

        assert!(!t.pending_owner_matches(a.index, 501, a.generation, &10));
        assert_eq!(
            t.promote(a.index, 501, a.generation, &10),
            Err(ExactError::Stale)
        );
    }

    #[test]
    fn failure_and_expiry_leave_established_intact() {
        let mut t = t(1);
        let a = t.admit_pending(501, 1).unwrap();
        t.promote(a.index, 501, a.generation, &1).unwrap();
        let b = t.admit_pending_until(501, 2, Some(5)).unwrap();
        assert_eq!(
            t.expire_pending(5),
            vec![Expired {
                index: b.index,
                generation: b.generation,
                conn: 2,
            }]
        );
        assert_eq!(t.conn_for_uid(501), Some(&1));
        assert_eq!(
            t.remove_exact(b.index, 501, b.generation, &2),
            Err(ExactError::Stale)
        );
    }

    #[test]
    fn capacity_rejects_new_uid_without_eviction() {
        let mut t = t(1);
        let a = t.admit_pending(501, 1).unwrap();
        t.promote(a.index, 501, a.generation, &1).unwrap();
        assert_eq!(t.admit_pending(502, 2), Err(Admit::Full));
        assert_eq!(t.conn_for_uid(501), Some(&1));
    }

    #[test]
    fn pending_only_entries_are_recycled_by_a_new_uid() {
        // The DoS shape: squatters hold pending (pre-hello) slots. A new uid
        // must still get in by recycling a pending-only entry, and the
        // squatter's connection is handed back for cancellation.
        let mut t = t(2);
        let a = t.admit_pending(501, 1).unwrap();
        let b = t.admit_pending(502, 2).unwrap();
        assert_eq!(b.replaced_pending, None);
        // Both pendings now occupy the two entries; a third uid recycles the
        // oldest pending-only entry instead of being rejected.
        let c = t.admit_pending(503, 3).unwrap();
        assert_eq!(c.replaced_pending, Some(1), "pending-only entry recycled");
        assert_eq!(c.index, a.index);
        // The evicted squatter can no longer promote its stale callback.
        assert_eq!(
            t.promote(a.index, 501, a.generation, &1),
            Err(ExactError::Stale)
        );
        // The surviving pending can still promote exactly.
        assert_eq!(t.promote(b.index, 502, b.generation, &2), Ok(None));
        assert!(t.is_connected(502));
    }

    #[test]
    fn recycled_table_still_rejects_once_every_entry_is_established() {
        let mut t = t(1);
        let a = t.admit_pending(501, 1).unwrap();
        t.promote(a.index, 501, a.generation, &1).unwrap();
        // Entry is established ⇒ not recyclable ⇒ Full (never evict).
        let c = t.admit_pending(503, 3);
        assert_eq!(c, Err(Admit::Full));
        assert_eq!(t.conn_for_uid(501), Some(&1));
        // Same uid may still replace its own pending alongside established.
        let b = t.admit_pending(501, 2).unwrap();
        assert_eq!(b.replaced_pending, None);
        assert_eq!(t.conn_for_uid(501), Some(&1), "established untouched");
        assert_eq!(t.promote(b.index, 501, b.generation, &2), Ok(Some(1)));
    }

    #[test]
    fn established_identity_is_exposed_for_revalidation() {
        let identity = crate::daemon::auth::PeerAdmissionIdentity {
            descriptor: crate::daemon::auth::DescriptorIdentity {
                inode: 1,
                device: 2,
                uid: 0,
                mode: 0o100755,
                regular_executable: true,
            },
            process: crate::daemon::auth::ProcessSnapshot {
                pid: 7,
                uid: 501,
                start_time: 9,
                audit_pid: 7,
                audit_uid: 501,
            },
        };
        let mut t = t(1);
        assert_eq!(t.established_identity_of(0), None);
        let a = t
            .admit_pending_identity_until(501, 1, None, Some(identity))
            .unwrap();
        // Pending identity is not yet the established one.
        assert_eq!(t.established_identity_of(a.index), None);
        t.promote_with_identity(a.index, 501, a.generation, &1, Some(&identity))
            .unwrap();
        assert_eq!(t.established_identity_of(a.index), Some(&identity));
    }

    #[test]
    fn stale_callbacks_cannot_touch_reused_entry() {
        let mut t = t(1);
        let a = t.admit_pending(501, 1).unwrap();
        assert_eq!(
            t.remove_exact(0, 501, a.generation, &9),
            Err(ExactError::Stale)
        );
        assert_eq!(t.remove_exact(0, 501, a.generation, &1), Ok(1));
        let b = t.admit_pending(502, 2).unwrap();
        assert_eq!(
            t.promote(b.index, 501, a.generation, &1),
            Err(ExactError::Stale)
        );
    }

    #[test]
    fn identity_mismatch_cannot_promote_pending_generation() {
        let identity = crate::daemon::auth::PeerAdmissionIdentity {
            descriptor: crate::daemon::auth::DescriptorIdentity {
                inode: 1,
                device: 2,
                uid: 0,
                mode: 0o100755,
                regular_executable: true,
            },
            process: crate::daemon::auth::ProcessSnapshot {
                pid: 7,
                uid: 501,
                start_time: 9,
                audit_pid: 7,
                audit_uid: 501,
            },
        };
        let mut changed = identity;
        changed.descriptor.inode += 1;
        let mut t = t(1);
        let a = t
            .admit_pending_identity_until(501, 1, None, Some(identity))
            .unwrap();
        assert_eq!(
            t.promote_with_identity(a.index, 501, a.generation, &1, Some(&changed)),
            Err(ExactError::Stale)
        );
        assert_eq!(t.pending_len(), 1);
    }
}
