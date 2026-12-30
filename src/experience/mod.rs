//! Experience Engine — what the state looks like, and where on the screen it goes.
//!
//! # Two jobs, and no third
//!
//! Every engine below this one answers a question about the application. This one answers the only question a
//! *person* asks: what is on screen now. That is two jobs — turning the machine's answers into display text
//! ([`paint`]) and deciding where that text sits in a window of a given width ([`layout`]) — and the milestone
//! exists because both jobs were being done in the wrong place.
//! [`Frame::render`](crate::execution::Frame::render) had a private formatting function in the execution engine
//! and a view's answer was a `String` by the time it left, which meant the machine owned presentation while the
//! subsystem built to own it held only a declared [`ViewKind`](crate::definition::ir::ViewKind) that nothing read.
//!
//! # This engine formats. It never evaluates.
//!
//! A binding is an expression, and expressions are evaluated by the execution engine at a focus, under a meter,
//! against a host. The experience engine is handed the resulting [`Cell`](crate::execution::Cell) — over the
//! activation's own report, never by asking for it. That is not shyness about a private method
//! (`Runtime::entry` is private, and stays private): it is that an expression evaluated twice is two chances to
//! disagree, and a screen that disagrees with the state about a derived value is the exact failure the rest of
//! this runtime has been built to make impossible. So nothing here imports
//! [`dependency`](crate::dependency) to work out what changed either — the rows a repaint covers arrive *with*
//! the repaint, and a renderer that re-walked the graph would be a second model of what-depends-on-what.
//!
//! # Nothing here is durable
//!
//! [`Region::Experience`](crate::memory::Region::Experience) is `Derived` and `Rebuilt`: a [`Tree`] is rebuilt from
//! the definition whenever a frame is asked for, and a [`Site`] lives in a process and dies with it. That is
//! Design F stated in this directory rather than a limitation of it — a journal of what the user was looking at
//! would be derived data on disk, and the runtime's rule is that derived data is rebuilt from the facts it
//! renders. It is why there is no `encode` anywhere in this module, while
//! [`codec`](crate::memory::codec) sits one directory away with every durable type in the runtime.
//!
//! # Files
//!
//! | file | owns |
//! |---|---|
//! | [`tree`] | the view as nodes: declared order, element identity, and the [`Site`] that survives an edit |
//! | [`paint`] | the rules that turn a [`Cell`](crate::execution::Cell) into text, and which way a column leans |
//! | [`layout`] | the frame: both shapes a [`ViewKind`](crate::definition::ir::ViewKind) declares, and the widths — plus [`Table`], which lays out a CLI report with that same arithmetic |
//! | [`error`] | the two asks a frame cannot honour, and the code each reports under |
//!
//! The rules themselves are free functions on purpose — [`paint::cell`] and [`paint::shows`] are what every
//! caller of a repaint uses — so they are reached through the file that states them rather than re-exported as
//! `experience::cell`, which would put a verb at the top of a subsystem whose top level is types.

pub mod error;
pub mod layout;
pub mod paint;
pub mod tree;

pub use error::{Error, Kind};
pub use layout::{Ask, Column, DEFAULT_WIDTH, Diff, Frame, Line, Table};
pub use tree::{Node, Site, Tree};
