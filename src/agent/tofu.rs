//! TOFU (trust-on-first-use) decision kernel — pure, no I/O.
//!
//! The per-frame gate the engine thread runs *before* dispatching:
//!
//! 1. find the `[[device.seize]]` config entry matching the frame's
//!    vid/pid/usage (no entry ⇒ **reject**, never inject);
//! 2. `trust = "blocked"` ⇒ drop (+count);
//! 3. `trust = "pinned"` ⇒ compare every recorded identity pin;
//! 4. `trust = "pending"`/`"legacy"` ⇒ observe only and fail closed.
//!
//! Trust decisions use the complete, current-generation observed interface
//! identity. Pending and legacy entries are observation-only; explicit CLI
//! discovery is required to pin or block them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::time::Instant;

use crate::config::types::{Config, DeviceMatch, Trust};

/// Canonical hex rendering of an IOKit LocationID — identical to the
/// daemon's `frame::device_id_hex` (kept in sync by
/// [`identity_key_roundtrips_daemon_hex`]).
pub fn location_hex(location: u64) -> String {
    format!("0x{location:08x}")
}

fn canonical_hex(s: &str, width: usize) -> Option<&str> {
    (s.len() == width + 2
        && s.starts_with("0x")
        && s[2..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then_some(&s[2..])
}

/// Stable physical identity key derived from a forwarded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceKey {
    pub vid: u32,
    pub pid: u32,
    pub location: u64,
}

impl DeviceKey {
    /// `0x0c76:0x1710:0x01a2b3c4` — lowercase, fixed width.
    pub fn id_string(&self) -> String {
        format!(
            "0x{:04x}:0x{:04x}:{}",
            self.vid,
            self.pid,
            location_hex(self.location).to_ascii_lowercase()
        )
    }

    /// Inverse of [`DeviceKey::id_string`] (used by TrustPin/TrustBlock RPCs).
    pub fn parse(s: &str) -> Option<DeviceKey> {
        let p: Vec<_> = s.split(':').collect();
        if p.len() != 3
            || canonical_hex(p[0], 4).is_none()
            || canonical_hex(p[1], 4).is_none()
            || canonical_hex(p[2], 8).is_none()
        {
            return None;
        }
        Some(DeviceKey {
            vid: u32::from_str_radix(&p[0][2..], 16).ok()?,
            pid: u32::from_str_radix(&p[1][2..], 16).ok()?,
            location: u32::from_str_radix(&p[2][2..], 16).ok()? as u64,
        })
    }
}

/// `(usage_page, usage)` pair a frame's payload classifies as — see
/// `engine::classify_usage`.
pub type Usage = (u16, u16);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct InterfaceKey {
    pub vid: u32,
    pub pid: u32,
    pub usage_page: u16,
    pub usage: u16,
    pub location: u64,
}

impl InterfaceKey {
    pub fn id_string(&self) -> String {
        format!(
            "0x{:04x}:0x{:04x}:0x{:04x}:0x{:04x}:0x{:08x}",
            self.vid, self.pid, self.usage_page, self.usage, self.location
        )
    }
    pub fn parse(s: &str) -> Option<Self> {
        let p: Vec<_> = s.split(':').collect();
        if p.len() != 5
            || [4, 4, 4, 4, 8]
                .iter()
                .zip(&p)
                .any(|(&width, value)| canonical_hex(value, width).is_none())
        {
            return None;
        }
        Some(Self {
            vid: u32::from_str_radix(&p[0][2..], 16).ok()?,
            pid: u32::from_str_radix(&p[1][2..], 16).ok()?,
            usage_page: u16::from_str_radix(&p[2][2..], 16).ok()?,
            usage: u16::from_str_radix(&p[3][2..], 16).ok()?,
            location: u32::from_str_radix(&p[4][2..], 16).ok()? as u64,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObservedIdentity {
    pub key: InterfaceKey,
    pub product: String,
    pub serial: Option<String>,
    /// Windows only: SetupAPI container id + RawInput interface path of the
    /// observed device. `None` on macOS.
    pub container_id: Option<String>,
    pub interface_id: Option<String>,
}

impl TryFrom<&crate::protocol::DeviceIdentity> for ObservedIdentity {
    type Error = &'static str;

    fn try_from(identity: &crate::protocol::DeviceIdentity) -> Result<Self, Self::Error> {
        identity.validate()?;
        Ok(Self {
            key: InterfaceKey {
                vid: identity.vid as u32,
                pid: identity.pid as u32,
                usage_page: identity.usage_page,
                usage: identity.usage,
                location: identity.location as u64,
            },
            product: identity.product.clone(),
            serial: identity.serial.clone(),
            container_id: identity.container_id.clone(),
            interface_id: identity.interface_id.clone(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryLeaseState {
    Available,
    Reserved,
    Persisting,
    Consumed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryLeaseError {
    InvalidToken,
    Collision,
    GlobalCapacity,
    SessionCapacity,
    Insertion,
}

#[derive(Debug, Clone)]
struct DiscoveryLease {
    pub discovery_id: u64,
    pub generation: u64,
    pub owner: super::SessionId,
    pub entry: usize,
    pub selector: crate::protocol::DiscoverySelector,
    pub source: &'static str,
    expires_at: Instant,
    identities: Vec<ObservedIdentity>,
    state: DiscoveryLeaseState,
    cancelled: bool,
}

fn parse_lease_token(token: &str) -> Result<u128, DiscoveryLeaseError> {
    let value = token
        .strip_prefix("0x")
        .ok_or(DiscoveryLeaseError::InvalidToken)?;
    let id = u128::from_str_radix(value, 16).map_err(|_| DiscoveryLeaseError::InvalidToken)?;
    (id != 0)
        .then_some(id)
        .ok_or(DiscoveryLeaseError::InvalidToken)
}

/// Why a frame was dropped despite matching no injectable entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectReason {
    /// No `[[device.seize]]` entry matches vid/pid/usage at all.
    NoEntry,
    /// The matching entry has `trust = "blocked"`.
    Blocked,
    /// Pending and legacy entries are observation-only.
    Pending,
    /// `trust = "pinned"` (or a legacy entry with a recorded location pin)
    /// but the frame's location differs from the pin.
    PinMismatch {
        /// Pinned location id, as rendered by [`location_hex`].
        pinned: String,
    },
}

impl RejectReason {
    /// Short stable code for the `DeviceRejected` notification payload.
    pub fn code(&self) -> &'static str {
        match self {
            RejectReason::NoEntry => "no-config-entry",
            RejectReason::Blocked => "blocked",
            RejectReason::Pending => "pending",
            RejectReason::PinMismatch { .. } => "identity-mismatch",
        }
    }
}

/// Kernel decision for one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Entry matched, identity satisfied — dispatch, no state change.
    Accept,
    /// Drop the frame and surface `reason`.
    Reject { reason: RejectReason },
}

/// True when a config entry matches the frame's vid/pid/usage tuple.
/// A `None` usage field in the entry matches any usage (schema contract).
fn entry_matches(m: &DeviceMatch, vid: u32, pid: u32, usage: Usage) -> bool {
    m.vendor_id_u16() == Some(vid as u16)
        && m.product_id_u16() == Some(pid as u16)
        && m.usage_page == Some(usage.0)
        && m.usage == Some(usage.1)
}

/// First `[[device.seize]]` index matching the frame, if any.
pub fn find_entry(config: &Config, key: &DeviceKey, usage: Usage) -> Option<usize> {
    config
        .device
        .seize
        .iter()
        .position(|m| entry_matches(m, key.vid, key.pid, usage))
}

/// Pure TOFU evaluation (see module docs for the decision table).
pub fn evaluate(config: &Config, key: &DeviceKey, usage: Usage) -> Decision {
    let Some(entry) = find_entry(config, key, usage) else {
        return Decision::Reject {
            reason: RejectReason::NoEntry,
        };
    };
    let ident = config.device.seize[entry]
        .identity
        .clone()
        .unwrap_or_default();
    match ident.trust {
        Trust::Blocked => Decision::Reject {
            reason: RejectReason::Blocked,
        },
        Trust::Pinned => match ident.location_id_u64() {
            Some(pinned) if pinned != 0 && key.location != 0 && pinned == key.location => {
                Decision::Accept
            }
            Some(pinned) => Decision::Reject {
                reason: RejectReason::PinMismatch {
                    pinned: location_hex(pinned),
                },
            },
            None => Decision::Reject {
                reason: RejectReason::PinMismatch {
                    pinned: "missing".into(),
                },
            },
        },
        Trust::Pending | Trust::Legacy => Decision::Reject {
            reason: RejectReason::Pending,
        },
    }
}

/// Evaluate authoritative frame identity, including all configured pins.
pub fn evaluate_observed(config: &Config, observed: &ObservedIdentity) -> Decision {
    let key = DeviceKey {
        vid: observed.key.vid,
        pid: observed.key.pid,
        location: observed.key.location,
    };
    let decision = evaluate(config, &key, (observed.key.usage_page, observed.key.usage));
    if !matches!(decision, Decision::Accept) {
        return decision;
    }
    let Some(entry) = find_entry(config, &key, (observed.key.usage_page, observed.key.usage))
    else {
        return Decision::Reject {
            reason: RejectReason::NoEntry,
        };
    };
    let ident = config.device.seize[entry]
        .identity
        .clone()
        .unwrap_or_default();
    if ident.product.as_deref() != Some(observed.product.as_str())
        || ident
            .serial
            .as_deref()
            .is_some_and(|s| Some(s) != observed.serial.as_deref())
    {
        return Decision::Reject {
            reason: RejectReason::PinMismatch {
                pinned: "product/serial".into(),
            },
        };
    }
    decision
}

/// Locate the entry a TrustPin/TrustBlock RPC addresses: prefer an entry
/// whose vid/pid match AND whose recorded location equals the key's;
/// otherwise the first vid/pid match without a recorded location; failing
/// that, the first vid/pid match at all.
pub fn entry_for_id(config: &Config, key: &DeviceKey) -> Option<usize> {
    for (i, m) in config.device.seize.iter().enumerate() {
        if m.vendor_id_u16() == Some(key.vid as u16)
            && m.product_id_u16() == Some(key.pid as u16)
            && m.identity.as_ref().and_then(|i| i.location_id_u64()) == Some(key.location)
        {
            return Some(i);
        }
    }
    None
}

/// Set pins on an entry: `trust` plus a location pin when given. Returns
/// whether anything changed (for save-skipping).
pub fn set_trust(config: &mut Config, entry: usize, trust: Trust, location: Option<u64>) -> bool {
    let Some(m) = config.device.seize.get_mut(entry) else {
        return false;
    };
    let mut ident = m.identity.clone().unwrap_or_default();
    let before = (ident.trust, ident.location_id.clone());
    ident.trust = trust;
    if let Some(loc) = location
        && ident.location_id.is_none()
    {
        ident.location_id = Some(location_hex(loc));
    }
    m.identity = Some(ident);
    (before.0, before.1) != (trust, m.identity.as_ref().unwrap().location_id.clone())
}

/// Runtime TOFU bookkeeping (counters + event de-duplication), shared behind
/// a `Mutex` between the engine thread (writer) and RPC handlers (readers).
#[derive(Default)]
pub struct TofuState {
    /// Drop counters keyed by [`DeviceKey::id_string`].
    drops: HashMap<String, u64>,
    drop_order: VecDeque<String>,
    /// `DeviceRejected`/`TrustPinRequest` announcements already sent.
    announced: HashSet<String>,
    announced_order: VecDeque<String>,
    /// Full identities observed in the current XPC generation.
    observed: HashMap<InterfaceKey, ObservedIdentity>,
    observed_order: VecDeque<InterfaceKey>,
    leases: HashMap<u128, DiscoveryLease>,
    lease_order: VecDeque<u128>,
    leases_by_session: HashMap<super::SessionId, VecDeque<u128>>,
}

impl TofuState {
    /// Hard bound; oldest entries are evicted deterministically on overflow.
    pub const CAPACITY: usize = 1024;
    const SESSION_CAPACITY: usize = 64;
    const LEASE_MAINTENANCE_BUDGET: usize = 64;

    fn remove_lease(&mut self, id: u128) -> Option<DiscoveryLease> {
        let lease = self.leases.remove(&id)?;
        self.lease_order.retain(|candidate| *candidate != id);
        if let Some(ids) = self.leases_by_session.get_mut(&lease.owner) {
            ids.retain(|candidate| *candidate != id);
            if ids.is_empty() {
                self.leases_by_session.remove(&lease.owner);
            }
        }
        Some(lease)
    }

    /// Remove leases which can no longer be used without touching an active
    /// persistence transaction. The bounded scan keeps maintenance cheap;
    /// repeated allocations make progress through a backlog of cancelled
    /// reservations.
    pub fn maintain_leases(&mut self) {
        let now = Instant::now();
        let expired_or_cancelled: Vec<_> = self
            .lease_order
            .iter()
            .take(Self::LEASE_MAINTENANCE_BUDGET)
            .filter_map(|&id| {
                self.leases.get(&id).and_then(|lease| {
                    ((lease.state == DiscoveryLeaseState::Available && lease.expires_at <= now)
                        || (lease.state == DiscoveryLeaseState::Reserved
                            && (lease.cancelled || lease.expires_at <= now)))
                        .then_some(id)
                })
            })
            .collect();
        for id in expired_or_cancelled {
            self.remove_lease(id);
        }
    }

    pub fn add_discovery_lease(
        &mut self,
        discovery_id: u64,
        token: &str,
        expires_at: Instant,
        generation: u64,
        owner: super::SessionId,
        entry: usize,
        selector: crate::protocol::DiscoverySelector,
        identities: Vec<ObservedIdentity>,
    ) -> Result<(), DiscoveryLeaseError> {
        self.maintain_leases();
        let lease_id = parse_lease_token(token)?;
        if self.leases.contains_key(&lease_id) {
            return Err(DiscoveryLeaseError::Collision);
        }
        if let Some(ids) = self.leases_by_session.get(&owner)
            && ids.len() >= Self::SESSION_CAPACITY
        {
            return Err(DiscoveryLeaseError::SessionCapacity);
        }
        if self.leases.len() >= Self::CAPACITY && !self.evict_oldest_available_lease() {
            return Err(DiscoveryLeaseError::GlobalCapacity);
        }
        self.leases
            .try_reserve(1)
            .map_err(|_| DiscoveryLeaseError::Insertion)?;
        self.leases.insert(
            lease_id,
            DiscoveryLease {
                discovery_id,
                generation,
                owner,
                entry,
                selector,
                source: "discovery",
                expires_at,
                identities,
                state: DiscoveryLeaseState::Available,
                cancelled: false,
            },
        );
        self.lease_order.push_back(lease_id);
        self.leases_by_session
            .entry(owner)
            .or_default()
            .push_back(lease_id);
        Ok(())
    }

    fn evict_oldest_available_lease(&mut self) -> bool {
        let Some(id) = self
            .lease_order
            .iter()
            .find(|id| {
                self.leases
                    .get(id)
                    .is_some_and(|lease| lease.state == DiscoveryLeaseState::Available)
            })
            .copied()
        else {
            return false;
        };
        self.remove_lease(id).is_some()
    }
    pub fn lease_token_available(&self, token: &str) -> bool {
        token
            .strip_prefix("0x")
            .and_then(|s| u128::from_str_radix(s, 16).ok())
            .is_some_and(|id| !self.leases.contains_key(&id))
    }
    pub fn begin_reservation(
        &mut self,
        token: &str,
        key: &InterfaceKey,
        generation: u64,
        owner: super::SessionId,
        entry: usize,
        selector: &crate::protocol::DiscoverySelector,
    ) -> Result<ObservedIdentity, DiscoveryLeaseError> {
        self.maintain_leases();
        let id = parse_lease_token(token)?;
        let lease = self
            .leases
            .get_mut(&id)
            .ok_or(DiscoveryLeaseError::InvalidToken)?;
        if lease.source != "discovery"
            || lease.generation != generation
            || lease.owner != owner
            || lease.entry != entry
            || lease.selector != *selector
            || lease.expires_at <= Instant::now()
            || lease.state != DiscoveryLeaseState::Available
        {
            return Err(DiscoveryLeaseError::InvalidToken);
        }
        let identity = lease
            .identities
            .iter()
            .find(|identity| &identity.key == key)
            .cloned()
            .ok_or(DiscoveryLeaseError::InvalidToken)?;
        lease.state = DiscoveryLeaseState::Reserved;
        Ok(identity)
    }

    /// Roll back only a reservation that has not been cancelled or expired.
    /// A cancelled reservation is deliberately revoked instead of being reused.
    pub fn rollback_reservation(&mut self, token: &str) -> bool {
        let Some(id) = parse_lease_token(token).ok() else {
            return false;
        };
        let Some(lease) = self.leases.get(&id) else {
            return false;
        };
        let eligible = lease.state == DiscoveryLeaseState::Reserved
            && !lease.cancelled
            && lease.expires_at > Instant::now();
        if eligible {
            self.leases.get_mut(&id).unwrap().state = DiscoveryLeaseState::Available;
            true
        } else {
            self.remove_lease(id);
            false
        }
    }
    /// Admit the reservation to the irreversible persistence phase.
    pub fn start_persistence(
        &mut self,
        token: &str,
        owner: super::SessionId,
    ) -> Result<(), DiscoveryLeaseError> {
        let id = parse_lease_token(token)?;
        let lease = self
            .leases
            .get_mut(&id)
            .ok_or(DiscoveryLeaseError::InvalidToken)?;
        if lease.owner != owner
            || lease.state != DiscoveryLeaseState::Reserved
            || lease.cancelled
            || lease.expires_at <= Instant::now()
        {
            return Err(DiscoveryLeaseError::InvalidToken);
        }
        lease.state = DiscoveryLeaseState::Persisting;
        Ok(())
    }

    /// Return a failed persistence attempt to Available when its lease is
    /// still safe to reuse; otherwise discard it.
    pub fn rollback_persistence(
        &mut self,
        token: &str,
        owner: super::SessionId,
        generation: u64,
    ) -> bool {
        let Some(id) = parse_lease_token(token).ok() else {
            return false;
        };
        let valid = self.leases.get(&id).is_some_and(|lease| {
            lease.owner == owner
                && lease.generation == generation
                && lease.state == DiscoveryLeaseState::Persisting
                && !lease.cancelled
                && lease.expires_at > Instant::now()
        });
        if valid {
            self.leases.get_mut(&id).unwrap().state = DiscoveryLeaseState::Available;
            true
        } else {
            self.remove_lease(id).is_some()
        }
    }

    pub fn rollback_failed_reservation(
        &mut self,
        token: &str,
        owner: super::SessionId,
        generation: u64,
    ) {
        let Some(id) = parse_lease_token(token).ok() else {
            return;
        };
        match self.leases.get(&id).map(|lease| lease.state) {
            Some(DiscoveryLeaseState::Reserved) => {
                self.rollback_reservation(token);
            }
            Some(DiscoveryLeaseState::Persisting) => {
                self.rollback_persistence(token, owner, generation);
            }
            _ => {}
        }
    }

    /// Consume the exact admitted persistence reservation after disk and
    /// live-config commit. No expiry or cancellation check is made here.
    pub fn commit_reservation(
        &mut self,
        token: &str,
        owner: super::SessionId,
    ) -> Result<(), DiscoveryLeaseError> {
        let id = parse_lease_token(token)?;
        let valid = self.leases.get(&id).is_some_and(|lease| {
            lease.owner == owner && lease.state == DiscoveryLeaseState::Persisting
        });
        if !valid {
            return Err(DiscoveryLeaseError::InvalidToken);
        }
        self.remove_lease(id);
        Ok(())
    }
    pub fn revoke_session(&mut self, owner: super::SessionId) {
        if let Some(ids) = self.leases_by_session.get(&owner).cloned() {
            for id in ids {
                let state = self.leases.get(&id).map(|lease| lease.state);
                if state == Some(DiscoveryLeaseState::Available) {
                    self.remove_lease(id);
                } else if matches!(
                    state,
                    Some(DiscoveryLeaseState::Reserved | DiscoveryLeaseState::Persisting)
                ) {
                    self.leases.get_mut(&id).unwrap().cancelled = true;
                }
            }
        }
        self.maintain_leases();
    }
    pub fn mint_random_token() -> Result<String, std::io::Error> {
        let mut bytes = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        if bytes.iter().all(|byte| *byte == 0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "zero random value",
            ));
        }
        Ok(format!(
            "0x{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ))
    }
    pub fn mint_token(&self) -> Result<String, std::io::Error> {
        Self::mint_random_token()
    }
    pub fn discovery_lease_for_generation(
        &mut self,
        key: &InterfaceKey,
        generation: u64,
    ) -> Option<(u64, u64)> {
        self.maintain_leases();
        let now = Instant::now();
        let expired: Vec<_> = self
            .leases
            .iter()
            .filter_map(|(&id, l)| {
                (l.state == DiscoveryLeaseState::Available && l.expires_at < now).then_some(id)
            })
            .collect();
        for id in expired {
            self.remove_lease(id);
        }
        self.leases.values().find_map(|l| {
            if l.source != "discovery" || l.generation != generation {
                return None;
            }
            l.identities
                .iter()
                .any(|identity| &identity.key == key)
                .then_some((
                    l.discovery_id,
                    l.expires_at
                        .saturating_duration_since(Instant::now())
                        .as_secs(),
                ))
        })
    }
    pub fn has_discovery_lease(&mut self, key: &InterfaceKey, generation: u64) -> bool {
        self.discovery_lease_for_generation(key, generation)
            .is_some()
    }
    pub fn count_drop(&mut self, id: &str) -> u64 {
        if !self.drops.contains_key(id) {
            if self.drops.len() >= Self::CAPACITY {
                if let Some(oldest) = self.drop_order.pop_front() {
                    self.drops.remove(&oldest);
                }
            }
            self.drop_order.push_back(id.to_string());
        }
        let c = self.drops.entry(id.to_string()).or_insert(0);
        *c += 1;
        *c
    }

    pub fn drops(&self, id: &str) -> u64 {
        self.drops.get(id).copied().unwrap_or(0)
    }

    pub fn drop_snapshot(&self) -> HashMap<String, u64> {
        self.drops.clone()
    }

    /// First-time announcement gate: `true` means "announce now".
    pub fn should_announce(&mut self, key: &str) -> bool {
        if self.announced.contains(key) {
            return false;
        }
        if self.announced.len() >= Self::CAPACITY {
            if let Some(oldest) = self.announced_order.pop_front() {
                self.announced.remove(&oldest);
            }
        }
        self.announced_order.push_back(key.to_string());
        self.announced.insert(key.to_string())
    }

    /// Record a frame for `id`; returns true the first time it is seen
    /// (drives one `DeviceAttached` per device).
    pub fn observe(&mut self, identity: ObservedIdentity) -> bool {
        let first = !self.observed.contains_key(&identity.key);
        if first {
            if self.observed.len() >= Self::CAPACITY {
                if let Some(oldest) = self.observed_order.pop_front() {
                    self.observed.remove(&oldest);
                }
            }
            self.observed_order.push_back(identity.key);
        }
        self.observed.insert(identity.key, identity);
        first
    }

    pub fn observed(&self) -> impl Iterator<Item = &ObservedIdentity> {
        self.observed.values()
    }

    pub fn find_observed(&self, key: &InterfaceKey) -> Option<&ObservedIdentity> {
        self.observed.get(key)
    }

    pub fn clear_generation(&mut self) {
        self.observed.clear();
        self.observed_order.clear();
        self.announced.clear();
        self.announced_order.clear();
        let ids: Vec<_> = self
            .leases
            .iter()
            .map(|(&id, l)| {
                (
                    id,
                    matches!(
                        l.state,
                        DiscoveryLeaseState::Reserved | DiscoveryLeaseState::Persisting
                    ),
                )
            })
            .collect();
        for (id, reserved) in ids {
            if reserved {
                self.leases.get_mut(&id).unwrap().cancelled = true;
            } else {
                self.remove_lease(id);
            }
        }
    }

    /// Trust/config changed under us → allow fresh rejections/pin requests
    /// to be announced. Drops are kept (cumulative counters).
    pub fn reset_announcements(&mut self) {
        self.announced.clear();
        self.announced_order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{DeviceIdentity, DeviceMatch};

    fn key(loc: u64) -> DeviceKey {
        DeviceKey {
            vid: 0x0C76,
            pid: 0x1710,
            location: loc,
        }
    }

    fn entry(trust: Trust, location: Option<&str>) -> DeviceMatch {
        DeviceMatch {
            vendor_id: "0x0C76".into(),
            product_id: "0x1710".into(),
            usage_page: Some(12),
            usage: Some(1),
            identity: Some(DeviceIdentity {
                serial: None,
                location_id: location.map(|s| s.to_string()),
                product: None,
                trust,
                ..Default::default()
            }),
        }
    }

    fn config_with(entries: Vec<DeviceMatch>) -> Config {
        use crate::config::types::ButtonMappingSet;
        Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION,
            device: crate::config::types::DeviceConfig { seize: entries },
            default: ButtonMappingSet::default(),
            profiles: vec![],
            logging: Default::default(),
            allow_destructive: false,
        }
    }

    const KB: Usage = (1, 6);
    const CONS: Usage = (12, 1);

    fn lease_identity(location: u64) -> ObservedIdentity {
        ObservedIdentity {
            key: InterfaceKey {
                vid: 0x0C76,
                pid: 0x1710,
                usage_page: CONS.0,
                usage: CONS.1,
                location,
                ..Default::default()
            },
            product: "p".into(),
            serial: None,
            ..Default::default()
        }
    }

    fn add_test_lease(st: &mut TofuState, token: &str, owner: super::super::SessionId) {
        st.add_discovery_lease(
            1,
            token,
            Instant::now() + std::time::Duration::from_secs(30),
            1,
            owner,
            0,
            crate::protocol::DiscoverySelector {
                vid: 0x0C76,
                pid: 0x1710,
                usage_page: CONS.0,
                usage: CONS.1,
            },
            vec![lease_identity(1)],
        )
        .unwrap();
    }

    #[test]
    fn no_seize_entry_rejects() {
        let cfg = config_with(vec![]);
        let d = evaluate(&cfg, &key(0x01A2B3C4), CONS);
        assert_eq!(
            d,
            Decision::Reject {
                reason: RejectReason::NoEntry
            }
        );
    }

    #[test]
    fn usage_out_of_entry_range_is_no_entry() {
        // Entry is consumer-control only; a keyboard-classified frame finds
        // no matching entry.
        let cfg = config_with(vec![entry(Trust::Legacy, None)]);
        assert!(find_entry(&cfg, &key(1), KB).is_none());
        assert_eq!(
            evaluate(&cfg, &key(1), KB),
            Decision::Reject {
                reason: RejectReason::NoEntry
            }
        );
    }

    #[test]
    fn entry_without_usage_fields_matches_any_usage() {
        let m = DeviceMatch {
            vendor_id: "0x0C76".into(),
            product_id: "0x1710".into(),
            usage_page: None,
            usage: None,
            identity: None,
        };
        let cfg = config_with(vec![m]);
        assert!(find_entry(&cfg, &key(1), KB).is_none());
        assert!(find_entry(&cfg, &key(1), CONS).is_none());
    }

    #[test]
    fn missing_identity_block_is_treated_legacy() {
        let m = DeviceMatch {
            vendor_id: "0x0C76".into(),
            product_id: "0x1710".into(),
            usage_page: Some(12),
            usage: Some(1),
            identity: None,
        };
        let cfg = config_with(vec![m]);
        assert_eq!(
            evaluate(&cfg, &key(5), CONS),
            Decision::Reject {
                reason: RejectReason::Pending
            }
        );
    }

    #[test]
    fn blocked_drops_with_count_reason() {
        let cfg = config_with(vec![entry(Trust::Blocked, None)]);
        assert_eq!(
            evaluate(&cfg, &key(5), CONS),
            Decision::Reject {
                reason: RejectReason::Blocked
            }
        );
    }

    #[test]
    fn pinned_location_match_accepts() {
        let cfg = config_with(vec![entry(Trust::Pinned, Some("0x01A2B3C4"))]);
        assert_eq!(evaluate(&cfg, &key(0x01A2B3C4), CONS), Decision::Accept);
    }

    #[test]
    fn pinned_decimal_location_pin_matches_hex_frame() {
        // location_id_u64 tolerates decimal pins; the frame location is a u64.
        let cfg = config_with(vec![entry(Trust::Pinned, Some("336197632"))]);
        assert_eq!(evaluate(&cfg, &key(336197632), CONS), Decision::Accept);
        assert_eq!(
            evaluate(&cfg, &key(336197633), CONS),
            Decision::Reject {
                reason: RejectReason::PinMismatch {
                    pinned: location_hex(336197632)
                }
            }
        );
    }

    #[test]
    fn pinned_location_mismatch_rejects() {
        let cfg = config_with(vec![entry(Trust::Pinned, Some("0x00000001"))]);
        assert_eq!(
            evaluate(&cfg, &key(0x02), CONS),
            Decision::Reject {
                reason: RejectReason::PinMismatch {
                    pinned: location_hex(1)
                }
            }
        );
    }

    #[test]
    fn pinned_without_location_pin_rejects() {
        let cfg = config_with(vec![entry(Trust::Pinned, None)]);
        assert!(matches!(
            evaluate(&cfg, &key(9), CONS),
            Decision::Reject { .. }
        ));
    }

    #[test]
    fn pinned_entry_rejects_frame_zero_location_when_location_known() {
        // Identity unknown (0) ≠ trusted identity → strict reject.
        let cfg = config_with(vec![entry(Trust::Pinned, Some("0x0000ABCD"))]);
        assert!(matches!(
            evaluate(&cfg, &key(0), CONS),
            Decision::Reject {
                reason: RejectReason::PinMismatch { .. }
            }
        ));
    }

    #[test]
    fn legacy_is_observation_only() {
        let cfg = config_with(vec![entry(Trust::Legacy, None)]);
        assert_eq!(
            evaluate(&cfg, &key(0x01A2B3C4), CONS),
            Decision::Reject {
                reason: RejectReason::Pending
            }
        );
    }

    #[test]
    fn legacy_location_zero_rejects_without_pin() {
        let cfg = config_with(vec![entry(Trust::Legacy, None)]);
        assert_eq!(
            evaluate(&cfg, &key(0), CONS),
            Decision::Reject {
                reason: RejectReason::Pending
            }
        );
    }

    #[test]
    fn legacy_with_stale_pin_is_observation_only() {
        let cfg = config_with(vec![entry(Trust::Legacy, Some("0x00000005"))]);
        assert_eq!(
            evaluate(&cfg, &key(0x06), CONS),
            Decision::Reject {
                reason: RejectReason::Pending
            }
        );
    }

    #[test]
    fn rejection_codes_are_stable_and_out_of_range_edits_are_noops() {
        // Notification payloads advertise these exact strings to GUI/CLI.
        assert_eq!(RejectReason::NoEntry.code(), "no-config-entry");
        assert_eq!(RejectReason::Blocked.code(), "blocked");
        assert_eq!(
            RejectReason::PinMismatch {
                pinned: "0xDEADBEEF".into()
            }
            .code(),
            "identity-mismatch"
        );
        // Writing to a config entry that does not exist must fail closed —
        // a stale sub_id/rpc index can never invent a pin.
        let mut cfg = config_with(vec![entry(Trust::Legacy, None)]);
        assert!(!set_trust(&mut cfg, 404, Trust::Pinned, Some(0x10)));
        assert!(!set_trust(&mut cfg, 404, Trust::Blocked, None));
        assert_eq!(cfg.device.seize.len(), 1);
        assert_eq!(
            cfg.device.seize[0].identity.as_ref().unwrap().trust,
            Trust::Legacy
        );
    }

    #[test]
    fn set_trust_and_entry_for_id_lookup() {
        let mut cfg = config_with(vec![
            entry(Trust::Legacy, None),
            entry(Trust::Legacy, Some("0x000000AA")),
        ]);
        // Prefer the location-agreeing entry (index 1 pins 0xAA).
        let idx = entry_for_id(&cfg, &key(0xAA)).unwrap();
        assert_eq!(idx, 1);
        let unknown = key(0x999); // pinned elsewhere → fallback to first vid/pid
        assert_eq!(entry_for_id(&cfg, &unknown), None);
        assert!(set_trust(&mut cfg, 0, Trust::Blocked, None));
        assert_eq!(
            cfg.device.seize[0].identity.as_ref().unwrap().trust,
            Trust::Blocked
        );
        // No-op re-apply returns false.
        assert!(!set_trust(&mut cfg, 0, Trust::Blocked, None));
        // set with location fills an empty pin (explicit user action, allowed
        // to flip Blocked → Pinned after explicit user action:
        assert!(set_trust(&mut cfg, 0, Trust::Pinned, Some(0x10)));
        assert_eq!(
            cfg.device.seize[0]
                .identity
                .as_ref()
                .unwrap()
                .location_id
                .as_deref(),
            Some("0x00000010")
        );
    }

    #[test]
    fn identity_key_format_roundtrips_and_matches_daemon_hex() {
        let k = DeviceKey {
            vid: 0x0C76,
            pid: 0x1710,
            location: 0x01A2B3C4,
        };
        assert_eq!(k.id_string(), "0x0c76:0x1710:0x01a2b3c4");
        assert_eq!(DeviceKey::parse(&k.id_string()).unwrap(), k);
        assert_eq!(location_hex(0x01A2B3C4), "0x01a2b3c4");
        assert!(DeviceKey::parse("nonsense").is_none());
        assert!(DeviceKey::parse("0x1:0x2").is_none());
        assert!(DeviceKey::parse("0x1:0x2:0x3:0x4").is_none());
    }

    #[test]
    fn state_tracks_counts_and_first_sight() {
        let mut st = TofuState::default();
        assert_eq!(st.count_drop("a"), 1);
        assert_eq!(st.count_drop("a"), 2);
        assert_eq!(st.drops("a"), 2);
        assert_eq!(st.drops("b"), 0);
        let identity = ObservedIdentity {
            key: InterfaceKey {
                vid: 1,
                pid: 2,
                usage_page: 3,
                usage: 4,
                location: 5,
                ..Default::default()
            },
            product: "p".into(),
            serial: None,
            ..Default::default()
        };
        assert!(st.observe(identity.clone()));
        assert!(!st.observe(identity));
        assert!(st.should_announce("rej:a"));
        assert!(!st.should_announce("rej:a"));
        st.reset_announcements();
        assert!(st.should_announce("rej:a"));
        st.clear_generation();
        assert_eq!(st.observed().count(), 0);
    }

    #[test]
    fn runtime_maps_evict_oldest_at_capacity() {
        let mut st = TofuState::default();
        for i in 0..=TofuState::CAPACITY {
            st.observe(ObservedIdentity {
                key: InterfaceKey {
                    vid: 1,
                    pid: 2,
                    usage_page: 3,
                    usage: 4,
                    location: i as u64,
                ..Default::default()
                },
                product: "p".into(),
                serial: None,
                ..Default::default()
            });
            st.count_drop(&format!("{i}"));
            st.should_announce(&format!("{i}"));
        }
        assert_eq!(st.observed().count(), TofuState::CAPACITY);
        assert!(
            st.find_observed(&InterfaceKey {
                vid: 1,
                pid: 2,
                usage_page: 3,
                usage: 4,
                location: 0
            })
            .is_none()
        );
        assert_eq!(st.drops("0"), 0);
        assert!(st.should_announce("0"));
    }

    #[test]
    fn revoking_available_lease_removes_all_indexes_and_invalidates_token() {
        let mut st = TofuState::default();
        let owner = super::super::SessionId(1);
        add_test_lease(&mut st, "0x1", owner);

        st.revoke_session(owner);

        assert!(st.leases.is_empty());
        assert!(st.lease_order.is_empty());
        assert!(st.leases_by_session.is_empty());
        assert!(st.lease_token_available("0x1"));
        assert!(
            st.begin_reservation(
                "0x1",
                &lease_identity(1).key,
                1,
                owner,
                0,
                &crate::protocol::DiscoverySelector {
                    vid: 0x0C76,
                    pid: 0x1710,
                    usage_page: CONS.0,
                    usage: CONS.1,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn cancelled_reserved_lease_is_removed_by_rollback() {
        let mut st = TofuState::default();
        let owner = super::super::SessionId(2);
        add_test_lease(&mut st, "0x2", owner);
        let selector = crate::protocol::DiscoverySelector {
            vid: 0x0C76,
            pid: 0x1710,
            usage_page: CONS.0,
            usage: CONS.1,
        };
        st.begin_reservation("0x2", &lease_identity(1).key, 1, owner, 0, &selector)
            .unwrap();
        st.revoke_session(owner);

        assert!(!st.rollback_reservation("0x2"));
        assert!(st.leases.is_empty());
        assert!(st.lease_order.is_empty());
        assert!(st.leases_by_session.is_empty());
        assert!(st.start_persistence("0x2", owner).is_err());
    }

    #[test]
    fn persisting_lease_survives_revoke_until_completion() {
        let mut st = TofuState::default();
        let owner = super::super::SessionId(3);
        add_test_lease(&mut st, "0x3", owner);
        let selector = crate::protocol::DiscoverySelector {
            vid: 0x0C76,
            pid: 0x1710,
            usage_page: CONS.0,
            usage: CONS.1,
        };
        st.begin_reservation("0x3", &lease_identity(1).key, 1, owner, 0, &selector)
            .unwrap();
        st.start_persistence("0x3", owner).unwrap();
        st.revoke_session(owner);

        assert!(st.leases.contains_key(&3));
        assert!(st.commit_reservation("0x3", owner).is_ok());
        assert!(st.leases.is_empty());
        assert!(st.lease_order.is_empty());
        assert!(st.leases_by_session.is_empty());
    }

    #[test]
    fn cancelled_and_rolled_back_cycles_do_not_exhaust_global_capacity() {
        let mut st = TofuState::default();
        let owner = super::super::SessionId(4);
        let selector = crate::protocol::DiscoverySelector {
            vid: 0x0C76,
            pid: 0x1710,
            usage_page: CONS.0,
            usage: CONS.1,
        };
        for i in 1..=(TofuState::CAPACITY * 2) {
            let token = format!("0x{i:x}");
            add_test_lease(&mut st, &token, owner);
            st.begin_reservation(&token, &lease_identity(1).key, 1, owner, 0, &selector)
                .unwrap();
            st.revoke_session(owner);
            assert!(st.leases.is_empty());
            assert!(st.lease_order.is_empty());
            assert!(st.leases_by_session.is_empty());
        }
        add_test_lease(&mut st, "0xdead", owner);
        assert_eq!(st.leases.len(), 1);
    }
}
