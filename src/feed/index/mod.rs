//! The Feed's record index (atpage-app's AtFeed data layer, ported): records
//! of the shown collections kept in IndexedDB across visits ([`store`],
//! [`persist`]), pages built from it by core, reading from PDSes only what
//! it does not know ([`page`]), and a live channel keeping the followed
//! accounts' records current in it ([`channel`], [`coverage`]).

pub mod channel;
pub mod coverage;
pub mod page;
pub mod persist;
pub mod store;
