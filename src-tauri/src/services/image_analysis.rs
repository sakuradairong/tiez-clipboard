use crate::database::DbState;
use crate::error::AppResult;
use tauri::State;
use tiez_core::services::image_analysis;
use tiez_core::services::image_analysis::ImageAnalysisResult;

#[tauri::command]
pub fn get_image_analysis(
    state: State<'_, DbState>,
    id: i64,
) -> AppResult<Option<ImageAnalysisResult>> {
    image_analysis::get_image_analysis(&state, id)
}

#[tauri::command]
pub async fn analyze_image_entry(
    state: State<'_, DbState>,
    id: i64,
    force: Option<bool>,
) -> AppResult<ImageAnalysisResult> {
    image_analysis::analyze_image_entry(&state, id, force).await
}
