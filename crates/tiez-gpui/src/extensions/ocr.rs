//! OCR and QR for one image entry. Recognition itself is `tiez-core`'s
//! Windows OCR plus the local QR decoder; this module only schedules it on
//! the ops worker and keeps the last result for the panel.

use tiez_core::services::image_analysis::ImageAnalysisResult;
use tiez_core::Core;

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub entry_id: i64,
    pub loading: bool,
    pub text: String,
    pub qr_codes: Vec<String>,
    pub language: Option<String>,
    pub persisted: bool,
    pub ocr_error: Option<String>,
    pub error: Option<String>,
}

impl Snapshot {
    pub fn idle() -> Self {
        Self {
            entry_id: 0,
            loading: false,
            text: String::new(),
            qr_codes: Vec::new(),
            language: None,
            persisted: false,
            ocr_error: None,
            error: None,
        }
    }
}

pub fn analyze(
    core: &Core,
    runtime: &'static tokio::runtime::Runtime,
    id: i64,
    force: bool,
) -> Snapshot {
    let db = core.db.clone();
    let result = runtime.block_on(tiez_core::services::image_analysis::analyze_image_entry(
        &db,
        id,
        Some(force),
    ));
    match result {
        Ok(value) => from_result(id, value),
        Err(err) => Snapshot {
            entry_id: id,
            loading: false,
            error: Some(err.to_string()),
            ..Snapshot::idle()
        },
    }
}

fn from_result(id: i64, value: ImageAnalysisResult) -> Snapshot {
    Snapshot {
        entry_id: id,
        loading: false,
        text: value.text,
        qr_codes: value.qr_codes,
        language: value.language,
        persisted: value.persisted,
        ocr_error: value.ocr_error,
        error: None,
    }
}
