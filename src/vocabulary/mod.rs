//! The command vocabulary: the verb table and the pages it renders.
//!
//! Both halves live in one module because they form one level, not two:
//! `surface` decides which verbs and flags exist and `help` renders the pages
//! from that table, so the two reference each other constantly and reference
//! nothing above them.
//!
//! They used to sit in `cli/` and at the crate root, which made the pair a
//! cycle that reached *up*: `help -> cli` (18 sites), `config -> cli` (3, for
//! the render slots), `commands -> cli` (2). A level that every layer below has
//! to name is a bottom level by position and a top level by name, and the
//! architecture audit measured exactly that. Read by `cli`, `commands`,
//! `config` and the tests, it is now one module under all of them.

pub(crate) mod help;
pub(crate) mod surface;
