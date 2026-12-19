//! Exact and sampled CFR reference algorithms for tiny poker games.
#![forbid(unsafe_code)]

pub mod average;
pub mod best_response;
pub mod delta;
pub mod full;
pub mod game;
pub mod kuhn;
pub mod leduc;
pub mod sample;
pub mod three_seat;
pub mod trace;

pub use game::{
    Action, CfrError, Deal, Game, InfoKey, InfoRow, Node, NodeId, Profile, Rank, RowId, Seat,
};
