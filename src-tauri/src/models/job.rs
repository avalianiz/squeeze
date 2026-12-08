use serde::{Deserialize, Serialize};

use crate::models::{CompressionSettings, JobKind, OutputMode, TrimRange};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Draft,
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionJob {
    pub id: String,
    pub input_path: String,
    pub output_path: Option<String>,
    pub status: JobStatus,
    pub error: Option<String>,
    pub progress_percent: f64,
    pub output_size_bytes: Option<u64>,
    /// Read when the job is added: replace mode overwrites the original.
    #[serde(default)]
    pub input_size_bytes: Option<u64>,
    pub settings: CompressionSettings,
    pub output_mode: OutputMode,
    pub trim: Option<TrimRange>,
    pub kind: JobKind,
    pub output_name: Option<String>,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub retried: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobProgress {
    pub job_id: String,
    pub elapsed_seconds: f64,
    pub duration_seconds: f64,
    pub percentage: f64,
    pub output_size_bytes: Option<u64>,
}
