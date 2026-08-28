use std::io::Cursor;

use writing_reconstruction::analyze::{AnalyzeConfig, EvidenceStatus, analyze_reader};

#[test]
fn reports_typed_and_clipboard_document_spans() {
    let report = analyze_reader(
        Cursor::new(include_str!("fixtures/construction_keys.jsonl")),
        include_str!("fixtures/final_document.txt"),
        AnalyzeConfig {
            app: Some("com.apple.TextEdit".to_owned()),
            min_words: 2,
        },
    )
    .expect("fixture should analyze");

    assert_eq!(report.typed_segments.len(), 2);
    assert_eq!(report.coverage.total_document_words, 19);
    assert_eq!(report.coverage.observed_as_typed_words, 8);
    assert_eq!(report.coverage.observed_on_clipboard_words, 11);
    assert_eq!(report.coverage.not_observed_as_typed_words, 0);
    assert!(report.spans.iter().any(|span| {
        span.status == EvidenceStatus::ObservedOnClipboard
            && span.text.contains("entire middle passage")
    }));
}
