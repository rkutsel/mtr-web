//! Pure, IO-free logic shared by the agent and the server.
//!
//! * [`model`]: what one MTR run observed, per TTL.
//! * [`path`]: canonical path form, hashing, AS path, noise-tolerant equivalence.
//! * [`detect`]: per-target route-change detector with hysteresis and flap marking.
//! * [`safety`]: which targets and parameters an agent may probe.

pub mod detect;
pub mod model;
pub mod path;
pub mod safety;

pub use detect::{
    ChangeEvent, ChangeKind, Detector, DetectorConfig, DetectorOutput, DetectorState, KnownPath,
};
pub use model::{AddrObservation, DestStats, HopObservation, RunObservation};
pub use path::{Path, PathHop};
pub use safety::{SafetyPolicy, TargetError};
