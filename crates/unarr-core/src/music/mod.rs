//! The music family, Lidarr's: artists and their metadata, albums with their
//! releases and media, tracks and track files (docs/phase-6-lidarr.md). The
//! twin of [`crate::tv`] and [`crate::movies`], three levels deep.

pub mod commands;
pub mod countries;
pub mod custom_script;
pub mod decision;
pub mod defaults;
pub mod downloads;
pub mod fingerprint;
pub mod housekeeping;
pub mod identification;
pub mod import;
pub mod manage;
pub mod metadata;
pub mod naming;
pub mod notifications;
pub mod parser;
pub mod quality;
pub mod refresh;
pub mod remote;
pub mod request;
pub mod search;
pub mod store;
pub mod tags;
pub mod watch;
