//! Reads XML files of any size without loading them into memory.
//!
//! [`scan`] finds the tags, [`index`] notes where the rows of a table are, and
//! [`rows`] reads the few rows that are on screen. [`compare`] finds the
//! differences between two files. [`edits`] keeps the changes to a file, and
//! [`merge`] those to two compared files. [`save`] writes them.
//!
//! [`tools`] change all rows of a table at once: a file goes through them piece
//! by piece on its way to the new file. [`check`] looks for mistakes in the XML,
//! and [`convert`] turns UTF-16 into UTF-8. [`path`] finds elements anywhere in a
//! file, and [`validate`] checks a file against an XSD schema.

mod ahead;
pub mod check;
pub mod compare;
pub mod convert;
pub mod edits;
mod export;
mod fast;
pub mod find;
pub mod index;
mod letters;
pub mod merge;
pub mod path;
pub mod rows;
pub mod save;
pub mod scan;
mod schema;
mod simple;
mod sort;
mod stream;
pub mod task;
pub mod tools;
pub mod validate;
