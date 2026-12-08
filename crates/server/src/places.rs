//! Places for connections. A connection starts as a newcomer: it has shown no token yet
//! (its TLS handshake, a request that has not been checked, a WebSocket before its
//! Hello). Once it shows a valid token it becomes a member's. The two kinds are counted
//! apart, so strangers can fill only the newcomers' places, never the members'; and when
//! those are full, the oldest newcomer makes way for the next one, so that someone with
//! a link still gets in through a flood from many addresses.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::watch;

/// Connections of members at once: the server keeps file handles for its own work, and an
/// operating system gives a process only so many.
pub const MAX_MEMBERS: usize = 512;
/// Connections that have not shown a token yet.
pub const MAX_NEWCOMERS: usize = 128;
/// ...from one address (see [`crate::tls::address_group`]), unless the server allows any
/// number from one address (behind a proxy).
pub const MAX_NEWCOMERS_PER_ADDRESS: usize = 32;

#[derive(Debug)]
pub struct Places {
    /// Members' connections from one address; 0 = no limit.
    max_per_address: usize,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    members: usize,
    members_from: HashMap<IpAddr, usize>,
    /// Oldest first.
    newcomers: VecDeque<(u64, Weak<Inner>)>,
    newcomers_from: HashMap<IpAddr, usize>,
    next_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Newcomer(u64),
    Member,
    /// Made way for a newer one: holds nothing, closes.
    Gone,
}

#[derive(Debug)]
struct Inner {
    places: Arc<Places>,
    address: IpAddr,
    kind: Mutex<Kind>,
    evicted: watch::Sender<bool>,
}

/// One connection's place, given back when the last clone is dropped.
#[derive(Debug, Clone)]
pub struct Place(Arc<Inner>);

fn up(map: &mut HashMap<IpAddr, usize>, address: IpAddr) {
    *map.entry(address).or_default() += 1;
}

fn down(map: &mut HashMap<IpAddr, usize>, address: IpAddr) {
    if let Some(n) = map.get_mut(&address) {
        *n -= 1;
        if *n == 0 {
            map.remove(&address);
        }
    }
}

impl Places {
    pub fn new(max_per_address: usize) -> Arc<Places> {
        Arc::new(Places { max_per_address, state: Mutex::default() })
    }

    fn newcomers_per_address(&self) -> usize {
        match self.max_per_address {
            0 => usize::MAX,
            n => n.min(MAX_NEWCOMERS_PER_ADDRESS),
        }
    }

    /// A newcomer's place for a connection from `ip`; none if its address has all it may.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Place> {
        let address = crate::tls::address_group(ip);
        let mut state = self.state.lock().expect("places");
        if state.newcomers_from.get(&address).copied().unwrap_or(0) >= self.newcomers_per_address()
        {
            return None;
        }
        while state.newcomers.len() >= MAX_NEWCOMERS {
            let Some((_, oldest)) = state.newcomers.pop_front() else { break };
            if let Some(oldest) = oldest.upgrade() {
                *oldest.kind.lock().expect("place") = Kind::Gone;
                down(&mut state.newcomers_from, oldest.address);
                oldest.evicted.send_replace(true);
            }
        }
        let id = state.next_id;
        state.next_id += 1;
        let inner = Arc::new(Inner {
            places: self.clone(),
            address,
            kind: Mutex::new(Kind::Newcomer(id)),
            evicted: watch::Sender::new(false),
        });
        state.newcomers.push_back((id, Arc::downgrade(&inner)));
        up(&mut state.newcomers_from, address);
        Some(Place(inner))
    }
}

impl Place {
    /// The connection showed a valid token: it takes a member's place, if one is free
    /// (otherwise it stays a newcomer).
    pub fn promote(&self) {
        let places = &self.0.places;
        let mut state = places.state.lock().expect("places");
        let mut kind = self.0.kind.lock().expect("place");
        let Kind::Newcomer(id) = *kind else { return };
        let from_here = state.members_from.get(&self.0.address).copied().unwrap_or(0);
        if state.members >= MAX_MEMBERS
            || (places.max_per_address > 0 && from_here >= places.max_per_address)
        {
            return;
        }
        state.newcomers.retain(|(n, _)| *n != id);
        down(&mut state.newcomers_from, self.0.address);
        state.members += 1;
        up(&mut state.members_from, self.0.address);
        *kind = Kind::Member;
    }

    /// Returns once this connection has had to make way for a newer one.
    pub async fn evicted(&self) {
        let mut rx = self.0.evicted.subscribe();
        let _ = rx.wait_for(|e| *e).await;
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let kind = *self.kind.get_mut().expect("place");
        // An evicted place holds nothing; and its last handle may go while `admit` holds
        // the lock.
        if kind == Kind::Gone {
            return;
        }
        let mut state = self.places.state.lock().expect("places");
        match kind {
            Kind::Newcomer(id) => {
                state.newcomers.retain(|(n, _)| *n != id);
                down(&mut state.newcomers_from, self.address);
            }
            Kind::Member => {
                state.members -= 1;
                down(&mut state.members_from, self.address);
            }
            Kind::Gone => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u32) -> IpAddr {
        IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + n))
    }

    fn counts(p: &Places) -> (usize, usize) {
        let s = p.state.lock().unwrap();
        (s.newcomers.len(), s.members)
    }

    #[test]
    fn an_address_has_only_so_many_newcomers() {
        let places = Places::new(64);
        let held: Vec<_> =
            (0..MAX_NEWCOMERS_PER_ADDRESS).map(|_| places.admit(ip(1)).unwrap()).collect();
        assert!(places.admit(ip(1)).is_none());
        assert!(places.admit(ip(2)).is_some());
        drop(held);
        assert!(places.admit(ip(1)).is_some(), "given back");
    }

    #[test]
    fn the_oldest_newcomer_makes_way() {
        let places = Places::new(64);
        let all: Vec<_> = (0..MAX_NEWCOMERS as u32).map(|n| places.admit(ip(n)).unwrap()).collect();
        let newest = places.admit(ip(10_000)).unwrap();
        assert!(*all[0].0.evicted.borrow(), "the oldest");
        assert!(!*all[1].0.evicted.borrow());
        assert!(!*newest.0.evicted.borrow());
        assert_eq!(counts(&places), (MAX_NEWCOMERS, 0));
        drop(all);
        assert_eq!(counts(&places), (1, 0), "the evicted one is not given back twice");
    }

    #[test]
    fn a_member_is_counted_apart_and_never_made_to_go() {
        let places = Places::new(64);
        let member = places.admit(ip(1)).unwrap();
        member.promote();
        assert_eq!(counts(&places), (0, 1));
        let strangers: Vec<_> =
            (0..MAX_NEWCOMERS as u32 * 2).map(|n| places.admit(ip(100 + n)).unwrap()).collect();
        assert!(!*member.0.evicted.borrow());
        assert_eq!(counts(&places), (MAX_NEWCOMERS, 1));
        drop(strangers);
        drop(member);
        assert_eq!(counts(&places), (0, 0));
    }

    #[test]
    fn members_from_one_address_are_limited_too() {
        let places = Places::new(2);
        let a = places.admit(ip(1)).unwrap();
        let b = places.admit(ip(1)).unwrap();
        a.promote();
        b.promote();
        let c = places.admit(ip(1)).unwrap();
        c.promote();
        assert_eq!(counts(&places), (1, 2), "the third stays a newcomer");
    }

    #[test]
    fn without_a_limit_per_address_one_address_may_have_many() {
        let places = Places::new(0);
        let held: Vec<_> = (0..MAX_NEWCOMERS_PER_ADDRESS * 2)
            .map(|_| places.admit(ip(1)).expect("a proxy's address"))
            .collect();
        for p in &held {
            p.promote();
        }
        assert_eq!(counts(&places), (0, held.len()));
    }

    /// Changing the address within a /64 gets no more places than staying on one.
    #[test]
    fn the_limit_per_address_holds_across_a_slash_64() {
        let places = Places::new(4);
        let held: Vec<_> = (1..=4)
            .map(|i| places.admit(format!("2001:db8::{i}").parse().unwrap()).expect("room"))
            .collect();
        assert!(places.admit("2001:db8::99".parse().unwrap()).is_none());
        assert!(places.admit("2001:db8:0:1::1".parse().unwrap()).is_some(), "another /64");
        drop(held);
        assert!(places.state.lock().unwrap().newcomers_from.is_empty(), "given back");
    }
}
