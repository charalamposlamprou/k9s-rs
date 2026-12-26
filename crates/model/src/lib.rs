//! The pure model: rows, tables, health, column fitting and kinds. No I/O, so
//! all of it is testable without a cluster.

pub mod columns;
pub mod feed;
pub mod health;
pub mod kinds;
pub mod logs;
pub mod table;
