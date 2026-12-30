//! Reads XML files of any size without loading them into memory.
//!
//! [`scan`] finds the tags, [`index`] notes where the rows of a table are, and
//! [`rows`] reads the few rows that are on screen. [`compare`] finds the
//! differences between two files. [`edits`] keeps the changes to a file, and
//! [`merge`] those to two compared files. [`save`] writes them.

pub mod compare;
pub mod edits;
pub mod index;
pub mod merge;
pub mod rows;
pub mod save;
pub mod scan;
