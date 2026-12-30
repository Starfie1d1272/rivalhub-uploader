//! Offline application service shared by the CLI and future desktop host.

mod analysis;
pub mod auth;
pub mod evidence;

pub use analysis::{InputError, analyze, inspect, max_zip_bytes};
pub use cs2_demo_analysis::{
    ANALYSIS_VERSION, AnalysisResult, AnalysisSession, RESULT_SCHEMA as ANALYSIS_SCHEMA,
    SEMANTIC_PROFILE, input::Request, quality::Severity, reader::Inspection,
};

pub mod exporter;

pub mod job;
