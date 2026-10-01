//! telos-system-core: one declarative prompt in; Truth from information, work from Truth.
//!
//! The outer loop turns information into Truth and Truth into work orders. The inner loop is an
//! agent tool in the work order's directory. Each step is a slot with a `null_form` and a
//! standard form, chosen by the configuration. See `DESIGN.md`.

pub mod agent;
pub mod browser;
pub mod capture;
pub mod composition;
pub mod contract;
pub mod errors;
pub mod events;
pub mod inspect;
pub mod knowledge;
pub mod model;
pub mod outer;
pub mod process;
pub mod registry;
pub mod server;
pub mod steps;
pub mod store;
pub mod telemetry;
pub mod tools;
pub mod values;
pub mod views;
