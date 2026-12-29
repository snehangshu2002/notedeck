//! Text recognized in scanned PDFs (`src-tauri/src/ocr.rs`).

use serde::{Deserialize, Serialize};

/// A word and its box, in fractions of the displayed page from the top left.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct OcrWord {
    pub t: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// What was recognized on one page (no lines: the page was read and has no text).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct OcrPage {
    pub page: u32,
    pub lines: Vec<Vec<OcrWord>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct OcrStatus {
    /// Fingerprint of the PDF the pages belong to; sent back with every page.
    pub version: String,
    /// "Tesseract" or "Windows"; None when there is nothing to recognize with.
    pub engine: Option<String>,
    pub languages: Vec<String>,
    pub language: String,
    /// Why nothing can be recognized, to show to the user.
    pub problem: Option<String>,
    pub pages: Vec<OcrPage>,
}
