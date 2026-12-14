//! The executable newtypes of the epoch layer and their views into the model.
//!
//! The house rule asks for a newtype for every kind of number that crosses a function
//! boundary. Milestone 1 adds two: arena block numbers and the retention count K.
use core::fmt;
use vstd::prelude::*;

verus! {

/// The number of a block in the arena: block 0 starts at the first sector after slot B.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockNo(pub u64);

impl View for BlockNo {
    type V = nat;

    open spec fn view(&self) -> nat {
        self.0 as nat
    }
}

/// How many epochs a root retains: K, at least 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Retention(u64);

impl View for Retention {
    type V = nat;

    closed spec fn view(&self) -> nat {
        self.0 as nat
    }
}

impl Retention {
    /// A retention of `k` epochs, or `None` for 0: a root must keep at least the epoch
    /// it commits.
    #[must_use]
    pub const fn new(k: u64) -> (r: Option<Self>)
        ensures
            r matches Some(x) ==> x@ == k as nat,
            r is Some <==> k >= 1,
    {
        if k == 0 {
            None
        } else {
            Some(Self(k))
        }
    }

    /// The number of epochs retained.
    #[must_use]
    pub const fn get(self) -> (k: u64)
        ensures
            k as nat == self@,
    {
        self.0
    }
}

} // verus!
impl fmt::Display for BlockNo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for Retention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
