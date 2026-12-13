//! Per-search port mappings: device-network port -> searching client.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

/// Cap on distinct responders tracked per mapping. Replies from responders
/// beyond this are still bounded by the per-search total.
const MAX_RESPONDERS: usize = 64;

#[derive(Debug, Clone)]
pub struct Mapping {
    pub client: SocketAddrV4,
    /// Lowercased ST, used for dedupe.
    pub st: String,
    pub created: Instant,
    pub expires: Instant,
    pub searches: u32,
    pub replies: u32,
    /// Replies dropped because `max_replies_per_search` was reached.
    pub capped: u32,
    /// (responder, replies delivered) in arrival order.
    pub responders: Vec<(Ipv4Addr, u32)>,
}

impl Mapping {
    /// Whether another reply from `from` fits within the per-search and
    /// per-device caps (flood guard).
    pub fn reply_allowed(&self, from: Ipv4Addr, max_total: u32, max_per_device: u32) -> bool {
        if self.replies >= max_total {
            return false;
        }
        let from_dev = self
            .responders
            .iter()
            .find(|(ip, _)| *ip == from)
            .map_or(0, |(_, n)| *n);
        from_dev < max_per_device
    }

    pub fn note_reply(&mut self, from: Ipv4Addr) {
        self.replies += 1;
        if let Some((_, n)) = self.responders.iter_mut().find(|(ip, _)| *ip == from) {
            *n += 1;
        } else if self.responders.len() < MAX_RESPONDERS {
            self.responders.push((from, 1));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alloc {
    /// A new mapping was created on this port.
    New(u16),
    /// A live mapping for the same client and ST was extended.
    Existing(u16),
}

impl Alloc {
    pub fn port(self) -> u16 {
        match self {
            Alloc::New(p) | Alloc::Existing(p) => p,
        }
    }
}

pub struct MappingTable {
    start: u16,
    slots: Vec<Option<Mapping>>,
    /// Next slot to try; allocation cycles so ports are reused as late as possible.
    next: usize,
    active: usize,
    limit: usize,
}

impl MappingTable {
    pub fn new(start: u16, end: u16, limit: usize) -> Self {
        let len = (end - start) as usize + 1;
        Self {
            start,
            slots: vec![None; len],
            next: 0,
            active: 0,
            limit: limit.min(len),
        }
    }

    pub fn active(&self) -> usize {
        self.active
    }

    fn index(&self, port: u16) -> Option<usize> {
        let i = port.checked_sub(self.start)? as usize;
        (i < self.slots.len()).then_some(i)
    }

    /// Find a live mapping for (client, st) and extend it, or allocate a new port.
    /// Returns `None` when the table is full.
    pub fn get_or_insert(
        &mut self,
        client: SocketAddrV4,
        st: &str,
        now: Instant,
        ttl: Duration,
    ) -> Option<Alloc> {
        let st = st.trim().to_ascii_lowercase();
        let expires = now + ttl;

        if let Some(i) = self.slots.iter().position(|s| {
            s.as_ref()
                .is_some_and(|m| m.client == client && m.st == st && m.expires > now)
        }) {
            let m = self.slots[i].as_mut().unwrap();
            m.expires = m.expires.max(expires);
            m.searches += 1;
            return Some(Alloc::Existing(self.start + i as u16));
        }

        if self.active >= self.limit {
            return None;
        }
        let len = self.slots.len();
        for k in 0..len {
            let i = (self.next + k) % len;
            if self.slots[i].is_none() {
                self.slots[i] = Some(Mapping {
                    client,
                    st,
                    created: now,
                    expires,
                    searches: 1,
                    replies: 0,
                    capped: 0,
                    responders: Vec::new(),
                });
                self.active += 1;
                self.next = (i + 1) % len;
                return Some(Alloc::New(self.start + i as u16));
            }
        }
        None
    }

    /// The live mapping for a device-network port, if any.
    pub fn lookup(&mut self, port: u16, now: Instant) -> Option<&mut Mapping> {
        let i = self.index(port)?;
        self.slots[i].as_mut().filter(|m| m.expires > now)
    }

    /// Remove and return expired mappings.
    pub fn sweep(&mut self, now: Instant) -> Vec<(u16, Mapping)> {
        let mut out = Vec::new();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.as_ref().is_some_and(|m| m.expires <= now) {
                out.push((self.start + i as u16, slot.take().unwrap()));
                self.active -= 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(last: u8, port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, last), port)
    }

    const TTL: Duration = Duration::from_secs(5);

    #[test]
    fn allocates_cyclically() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41903, 4);
        assert_eq!(
            t.get_or_insert(client(1, 1000), "roku:ecp", t0, TTL),
            Some(Alloc::New(41900))
        );
        assert_eq!(
            t.get_or_insert(client(1, 1001), "roku:ecp", t0, TTL),
            Some(Alloc::New(41901))
        );
        // Free the first two; the next allocation still moves forward, not back to 41900.
        t.sweep(t0 + TTL);
        assert_eq!(t.active(), 0);
        let t1 = t0 + TTL;
        assert_eq!(
            t.get_or_insert(client(1, 1002), "roku:ecp", t1, TTL),
            Some(Alloc::New(41902))
        );
        assert_eq!(
            t.get_or_insert(client(1, 1003), "roku:ecp", t1, TTL),
            Some(Alloc::New(41903))
        );
        assert_eq!(
            t.get_or_insert(client(1, 1004), "roku:ecp", t1, TTL),
            Some(Alloc::New(41900))
        );
    }

    #[test]
    fn dedupe_extends_expiry() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 100);
        let c = client(17, 5000);
        assert_eq!(
            t.get_or_insert(c, "roku:ecp", t0, TTL),
            Some(Alloc::New(41900))
        );
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(
            t.get_or_insert(c, "ROKU:ECP", t1, TTL),
            Some(Alloc::Existing(41900))
        );
        assert_eq!(t.active(), 1);
        let m = t.lookup(41900, t1).unwrap();
        assert_eq!(m.searches, 2);
        assert_eq!(m.expires, t1 + TTL);
        // Different ST or different client port => separate mapping.
        assert_eq!(
            t.get_or_insert(c, "ssdp:all", t1, TTL),
            Some(Alloc::New(41901))
        );
        assert_eq!(
            t.get_or_insert(client(17, 5001), "roku:ecp", t1, TTL),
            Some(Alloc::New(41902))
        );
    }

    #[test]
    fn shorter_ttl_does_not_shrink_expiry() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 100);
        let c = client(17, 5000);
        t.get_or_insert(c, "roku:ecp", t0, Duration::from_secs(7));
        t.get_or_insert(c, "roku:ecp", t0, Duration::from_secs(3));
        assert_eq!(
            t.lookup(41900, t0).unwrap().expires,
            t0 + Duration::from_secs(7)
        );
    }

    #[test]
    fn expiry_and_lookup() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 100);
        t.get_or_insert(client(17, 5000), "roku:ecp", t0, TTL);
        assert!(t.lookup(41900, t0 + Duration::from_millis(4999)).is_some());
        // Expired but not yet swept: lookup refuses it.
        assert!(t.lookup(41900, t0 + TTL).is_none());
        assert!(t.lookup(41901, t0).is_none());
        assert!(t.lookup(41899, t0).is_none());
        assert!(t.lookup(42000, t0).is_none());
        let gone = t.sweep(t0 + TTL);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].0, 41900);
        assert_eq!(gone[0].1.client, client(17, 5000));
        assert_eq!(t.active(), 0);
    }

    #[test]
    fn expired_mapping_is_not_deduped() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 100);
        let c = client(17, 5000);
        t.get_or_insert(c, "roku:ecp", t0, TTL);
        // Same key after expiry (unswept) gets a fresh port, not the stale one.
        assert_eq!(
            t.get_or_insert(c, "roku:ecp", t0 + TTL, TTL),
            Some(Alloc::New(41901))
        );
    }

    #[test]
    fn full_table_drops() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 3);
        for p in 0..3 {
            assert!(t
                .get_or_insert(client(1, 1000 + p), "roku:ecp", t0, TTL)
                .is_some());
        }
        assert_eq!(t.get_or_insert(client(1, 2000), "roku:ecp", t0, TTL), None);
        // Dedupe still works when full.
        assert_eq!(
            t.get_or_insert(client(1, 1000), "roku:ecp", t0, TTL),
            Some(Alloc::Existing(41900))
        );
        t.sweep(t0 + TTL);
        assert!(t
            .get_or_insert(client(1, 2000), "roku:ecp", t0 + TTL, TTL)
            .is_some());
    }

    #[test]
    fn responders_recorded_once() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 100);
        t.get_or_insert(client(17, 5000), "roku:ecp", t0, TTL);
        let m = t.lookup(41900, t0).unwrap();
        let roku = Ipv4Addr::new(192, 168, 5, 20);
        m.note_reply(roku);
        m.note_reply(roku);
        m.note_reply(Ipv4Addr::new(192, 168, 5, 21));
        assert_eq!(m.replies, 3);
        assert_eq!(
            m.responders,
            vec![(roku, 2), (Ipv4Addr::new(192, 168, 5, 21), 1)]
        );
    }

    #[test]
    fn reply_caps_per_device_and_total() {
        let t0 = Instant::now();
        let mut t = MappingTable::new(41900, 41999, 100);
        t.get_or_insert(client(17, 5000), "ssdp:all", t0, TTL);
        let m = t.lookup(41900, t0).unwrap();
        let flooder = Ipv4Addr::new(192, 168, 5, 77);
        let roku = Ipv4Addr::new(192, 168, 5, 20);
        // Per-device cap 3, total cap 5.
        for _ in 0..3 {
            assert!(m.reply_allowed(flooder, 5, 3));
            m.note_reply(flooder);
        }
        assert!(!m.reply_allowed(flooder, 5, 3), "flooder capped");
        // A flooding device does not starve others.
        assert!(m.reply_allowed(roku, 5, 3));
        m.note_reply(roku);
        assert!(m.reply_allowed(Ipv4Addr::new(192, 168, 5, 21), 5, 3));
        m.note_reply(Ipv4Addr::new(192, 168, 5, 21));
        // Total cap reached.
        assert!(!m.reply_allowed(roku, 5, 3));
        assert!(!m.reply_allowed(Ipv4Addr::new(192, 168, 5, 1), 5, 3));
    }
}
