use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::BufRead;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::event::{ClipboardData, Event, EventType, KeyData, PasteData};

const COMMAND_FLAG: u64 = 0x0010_0000;
const CONTROL_FLAG: u64 = 0x0004_0000;
const MAX_MATCH_CANDIDATES: usize = 1_000_000;

#[derive(Clone, Debug)]
pub struct AnalyzeConfig {
    pub app: Option<String>,
    pub min_words: usize,
}

impl Default for AnalyzeConfig {
    fn default() -> Self {
        Self {
            app: None,
            min_words: 2,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TypedSegment {
    pub app: Option<String>,
    pub start_time_ns: u64,
    pub end_time_ns: u64,
    pub text: String,
    pub event_ids: Vec<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ClipboardObservation {
    pub clipboard_id: String,
    pub time_ns: u64,
    pub app: Option<String>,
    pub text: String,
    pub initial: bool,
    pub source: ClipboardEvidenceSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_event_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardEvidenceSource {
    ClipboardChange,
    CommandVPaste,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    ObservedAsTyped,
    ObservedOnClipboard,
    NotObservedAsTyped,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DocumentSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub status: EvidenceStatus,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub typed_segment_indexes: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clipboard_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MatchEvidence {
    pub document_start_byte: usize,
    pub document_end_byte: usize,
    pub typed_segment_index: usize,
    pub word_count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ClipboardMatchEvidence {
    pub document_start_byte: usize,
    pub document_end_byte: usize,
    pub clipboard_id: String,
    pub word_count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CoverageSummary {
    pub total_document_words: usize,
    pub observed_as_typed_words: usize,
    pub observed_on_clipboard_words: usize,
    pub not_observed_as_typed_words: usize,
    pub typed_percent: f64,
    pub clipboard_percent: f64,
    pub observed_evidence_percent: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ConstructionReport {
    pub target_app: Option<String>,
    pub apps_seen: BTreeMap<String, usize>,
    pub key_down_events: usize,
    pub text_key_events_for_target: usize,
    pub typed_segments: Vec<TypedSegment>,
    pub clipboard_items: Vec<ClipboardObservation>,
    pub coverage: CoverageSummary,
    pub spans: Vec<DocumentSpan>,
    pub matches: Vec<MatchEvidence>,
    pub clipboard_matches: Vec<ClipboardMatchEvidence>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
struct Token {
    normalized: String,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug)]
struct Candidate {
    segment_index: usize,
    typed_start: usize,
    document_start: usize,
    length: usize,
}

#[derive(Clone, Debug)]
struct ClipboardCandidate {
    item_index: usize,
    document_start: usize,
    length: usize,
}

#[derive(Default)]
struct SegmentBuilder {
    app: Option<String>,
    start_time_ns: Option<u64>,
    end_time_ns: u64,
    text: String,
    event_ids: Vec<u64>,
}

impl SegmentBuilder {
    fn append(&mut self, event: &Event, text: &str) {
        if self.start_time_ns.is_none() {
            self.app = event.app.clone();
            self.start_time_ns = Some(event.time_ns);
        }
        self.end_time_ns = event.time_ns;
        self.text.push_str(text);
        self.event_ids.push(event.id);
    }

    fn backspace(&mut self, event: &Event) {
        self.text.pop();
        if self.start_time_ns.is_some() {
            self.end_time_ns = event.time_ns;
            self.event_ids.push(event.id);
        }
    }

    fn take(&mut self) -> Option<TypedSegment> {
        let start_time_ns = self.start_time_ns.take()?;
        let segment = TypedSegment {
            app: self.app.take(),
            start_time_ns,
            end_time_ns: self.end_time_ns,
            text: std::mem::take(&mut self.text),
            event_ids: std::mem::take(&mut self.event_ids),
        };
        if segment
            .text
            .chars()
            .any(|character| character.is_alphanumeric())
        {
            Some(segment)
        } else {
            None
        }
    }
}

pub fn analyze_reader(
    reader: impl BufRead,
    document: &str,
    config: AnalyzeConfig,
) -> Result<ConstructionReport> {
    if config.min_words == 0 {
        bail!("min_words must be at least 1");
    }
    let events = read_events(reader)?;
    let mut apps_seen = BTreeMap::new();
    let mut key_down_events = 0;
    let mut text_events_by_app: BTreeMap<String, usize> = BTreeMap::new();
    let mut clipboard_items = Vec::new();
    let mut warnings = Vec::new();

    for event in &events {
        if event.kind == EventType::ObservationFailed {
            let message = event
                .data
                .get("message")
                .and_then(|value| value.as_str())
                .unwrap_or("recorder observation failed");
            warnings.push(format!("event {}: {message}", event.id));
        }
        if event.kind == EventType::ClipboardChanged {
            let clipboard: ClipboardData = serde_json::from_value(event.data.clone())
                .with_context(|| format!("invalid clipboard data in event {}", event.id))?;
            clipboard_items.push(ClipboardObservation {
                clipboard_id: clipboard.clipboard_id,
                time_ns: event.time_ns,
                app: event.app.clone(),
                text: clipboard.text,
                initial: clipboard.initial,
                source: ClipboardEvidenceSource::ClipboardChange,
                trigger_event_id: None,
            });
        }
        if event.kind == EventType::Paste {
            let paste: PasteData = serde_json::from_value(event.data.clone())
                .with_context(|| format!("invalid paste data in event {}", event.id))?;
            clipboard_items.push(ClipboardObservation {
                clipboard_id: paste.clipboard_id,
                time_ns: event.time_ns,
                app: event.app.clone(),
                text: paste.text,
                initial: false,
                source: ClipboardEvidenceSource::CommandVPaste,
                trigger_event_id: Some(paste.trigger_event_id),
            });
        }
        if event.kind != EventType::KeyDown {
            continue;
        }
        key_down_events += 1;
        let app_name = event.app.as_deref().unwrap_or("unknown").to_owned();
        *apps_seen.entry(app_name.clone()).or_insert(0) += 1;
        if let Ok(key) = serde_json::from_value::<KeyData>(event.data.clone())
            && is_text_input(&key)
        {
            *text_events_by_app.entry(app_name).or_insert(0) += 1;
        }
    }

    let target_app = config.app.or_else(|| {
        text_events_by_app
            .into_iter()
            .max_by(|(left_app, left_count), (right_app, right_count)| {
                left_count
                    .cmp(right_count)
                    .then_with(|| right_app.cmp(left_app))
            })
            .map(|(app, _)| app)
    });
    if target_app.is_none() {
        warnings.push("no text-producing keyboard events were found".to_owned());
    }

    let (typed_segments, text_key_events_for_target) =
        build_typed_segments(&events, target_app.as_deref())?;
    let alignment = align_document(
        document,
        &typed_segments,
        &clipboard_items,
        config.min_words,
    )?;
    warnings.push(
        "not_observed_as_typed is an evidence gap, not proof of paste; text may predate the recording or come from dictation, autocorrect, an input method, or another unobserved source"
            .to_owned(),
    );
    warnings.push(
        "observed_on_clipboard means the text matched a recorded clipboard value; it does not prove that this occurrence was pasted into the document"
            .to_owned(),
    );

    Ok(ConstructionReport {
        target_app,
        apps_seen,
        key_down_events,
        text_key_events_for_target,
        typed_segments,
        clipboard_items,
        coverage: alignment.coverage,
        spans: alignment.spans,
        matches: alignment.matches,
        clipboard_matches: alignment.clipboard_matches,
        warnings,
    })
}

fn read_events(reader: impl BufRead) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    let mut previous_id = None;
    let mut previous_time = None;
    for (line_index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("failed to read JSONL line {}", line_index + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let event: Event = serde_json::from_str(&line)
            .with_context(|| format!("invalid JSONL event on line {}", line_index + 1))?;
        if previous_id.is_some_and(|id| event.id <= id) {
            bail!(
                "event IDs are not strictly increasing at line {}",
                line_index + 1
            );
        }
        if previous_time.is_some_and(|time| event.time_ns < time) {
            bail!("timestamps move backwards at line {}", line_index + 1);
        }
        previous_id = Some(event.id);
        previous_time = Some(event.time_ns);
        events.push(event);
    }
    Ok(events)
}

fn build_typed_segments(
    events: &[Event],
    target_app: Option<&str>,
) -> Result<(Vec<TypedSegment>, usize)> {
    let mut segments = Vec::new();
    let mut builder = SegmentBuilder::default();
    let mut text_event_count = 0;

    for event in events
        .iter()
        .filter(|event| event.kind == EventType::KeyDown)
    {
        let event_app = event.app.as_deref().unwrap_or("unknown");
        if target_app.is_some_and(|target| target != event_app) {
            if let Some(segment) = builder.take() {
                segments.push(segment);
            }
            continue;
        }
        if builder.start_time_ns.is_some()
            && builder.app.as_deref() != event.app.as_deref()
            && let Some(segment) = builder.take()
        {
            segments.push(segment);
        }

        let key: KeyData = serde_json::from_value(event.data.clone())
            .with_context(|| format!("invalid key data in event {}", event.id))?;
        if key.flags & (COMMAND_FLAG | CONTROL_FLAG) != 0 || is_segment_break_key(key.keycode) {
            if let Some(segment) = builder.take() {
                segments.push(segment);
            }
            continue;
        }
        if key.keycode == 51 {
            builder.backspace(event);
            continue;
        }

        if let Some(text) = normalized_key_text(&key) {
            text_event_count += 1;
            builder.append(event, &text);
        }
    }
    if let Some(segment) = builder.take() {
        segments.push(segment);
    }
    Ok((segments, text_event_count))
}

fn is_text_input(key: &KeyData) -> bool {
    key.flags & (COMMAND_FLAG | CONTROL_FLAG) == 0
        && key.keycode != 51
        && !is_segment_break_key(key.keycode)
        && normalized_key_text(key).is_some()
}

fn normalized_key_text(key: &KeyData) -> Option<String> {
    let text = match (key.text.as_deref(), key.keycode) {
        (Some(text), _) => text.replace('\r', "\n"),
        (None, 36) => "\n".to_owned(),
        (None, 48) => "\t".to_owned(),
        (None, 49) => " ".to_owned(),
        (None, _) => return None,
    };
    if text
        .chars()
        .all(|character| !character.is_control() || matches!(character, '\n' | '\t'))
    {
        Some(text)
    } else {
        None
    }
}

fn is_segment_break_key(keycode: u16) -> bool {
    matches!(keycode, 53 | 115 | 116 | 117 | 119 | 121 | 123..=126)
}

struct Alignment {
    coverage: CoverageSummary,
    spans: Vec<DocumentSpan>,
    matches: Vec<MatchEvidence>,
    clipboard_matches: Vec<ClipboardMatchEvidence>,
}

fn align_document(
    document: &str,
    typed_segments: &[TypedSegment],
    clipboard_items: &[ClipboardObservation],
    min_words: usize,
) -> Result<Alignment> {
    let document_tokens = tokenize(document);
    let typed_tokens: Vec<Vec<Token>> = typed_segments
        .iter()
        .map(|segment| tokenize(&segment.text))
        .collect();
    let mut positions: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, token) in document_tokens.iter().enumerate() {
        positions.entry(&token.normalized).or_default().push(index);
    }

    let mut candidates = Vec::new();
    for (segment_index, tokens) in typed_tokens.iter().enumerate() {
        for (typed_start, token) in tokens.iter().enumerate() {
            let Some(document_positions) = positions.get(token.normalized.as_str()) else {
                continue;
            };
            for &document_start in document_positions {
                if typed_start > 0
                    && document_start > 0
                    && tokens[typed_start - 1].normalized
                        == document_tokens[document_start - 1].normalized
                {
                    continue;
                }
                let mut length = 0;
                while typed_start + length < tokens.len()
                    && document_start + length < document_tokens.len()
                    && tokens[typed_start + length].normalized
                        == document_tokens[document_start + length].normalized
                {
                    length += 1;
                }
                if length >= min_words {
                    candidates.push(Candidate {
                        segment_index,
                        typed_start,
                        document_start,
                        length,
                    });
                    if candidates.len() > MAX_MATCH_CANDIDATES {
                        bail!(
                            "alignment produced too many repeated matches; increase --min-words or analyze a smaller document"
                        );
                    }
                }
            }
        }
    }
    candidates.sort_by(|left, right| {
        right
            .length
            .cmp(&left.length)
            .then_with(|| left.document_start.cmp(&right.document_start))
            .then_with(|| left.segment_index.cmp(&right.segment_index))
    });

    let mut document_used = vec![false; document_tokens.len()];
    let mut document_segments = vec![BTreeSet::new(); document_tokens.len()];
    let mut typed_used: Vec<Vec<bool>> = typed_tokens
        .iter()
        .map(|tokens| vec![false; tokens.len()])
        .collect();
    let mut accepted = Vec::new();
    for candidate in candidates {
        let document_range = candidate.document_start..candidate.document_start + candidate.length;
        let typed_range = candidate.typed_start..candidate.typed_start + candidate.length;
        if document_used[document_range.clone()]
            .iter()
            .any(|used| *used)
            || typed_used[candidate.segment_index][typed_range.clone()]
                .iter()
                .any(|used| *used)
        {
            continue;
        }
        document_used[document_range.clone()].fill(true);
        typed_used[candidate.segment_index][typed_range].fill(true);
        for token_index in document_range.clone() {
            document_segments[token_index].insert(candidate.segment_index);
        }
        accepted.push(MatchEvidence {
            document_start_byte: document_tokens[candidate.document_start].start,
            document_end_byte: document_tokens[candidate.document_start + candidate.length - 1].end,
            typed_segment_index: candidate.segment_index,
            word_count: candidate.length,
        });
    }
    accepted.sort_by_key(|evidence| evidence.document_start_byte);

    let clipboard_tokens: Vec<Vec<Token>> = clipboard_items
        .iter()
        .map(|item| tokenize(&item.text))
        .collect();
    let mut clipboard_candidates = Vec::new();
    for (item_index, tokens) in clipboard_tokens.iter().enumerate() {
        for (clipboard_start, token) in tokens.iter().enumerate() {
            let Some(document_positions) = positions.get(token.normalized.as_str()) else {
                continue;
            };
            for &document_start in document_positions {
                if clipboard_start > 0
                    && document_start > 0
                    && tokens[clipboard_start - 1].normalized
                        == document_tokens[document_start - 1].normalized
                {
                    continue;
                }
                let mut length = 0;
                while clipboard_start + length < tokens.len()
                    && document_start + length < document_tokens.len()
                    && tokens[clipboard_start + length].normalized
                        == document_tokens[document_start + length].normalized
                {
                    length += 1;
                }
                if length >= min_words {
                    clipboard_candidates.push(ClipboardCandidate {
                        item_index,
                        document_start,
                        length,
                    });
                    if clipboard_candidates.len() > MAX_MATCH_CANDIDATES {
                        bail!(
                            "clipboard alignment produced too many repeated matches; increase --min-words or analyze a smaller document"
                        );
                    }
                }
            }
        }
    }
    clipboard_candidates.sort_by(|left, right| {
        right
            .length
            .cmp(&left.length)
            .then_with(|| left.document_start.cmp(&right.document_start))
            .then_with(|| left.item_index.cmp(&right.item_index))
    });
    let mut clipboard_used = vec![false; document_tokens.len()];
    let mut document_clipboards = vec![BTreeSet::new(); document_tokens.len()];
    let mut clipboard_matches = Vec::new();
    for candidate in clipboard_candidates {
        let document_range = candidate.document_start..candidate.document_start + candidate.length;
        if document_used[document_range.clone()]
            .iter()
            .any(|used| *used)
            || clipboard_used[document_range.clone()]
                .iter()
                .any(|used| *used)
        {
            continue;
        }
        clipboard_used[document_range.clone()].fill(true);
        let clipboard_id = clipboard_items[candidate.item_index].clipboard_id.clone();
        for token_index in document_range.clone() {
            document_clipboards[token_index].insert(clipboard_id.clone());
        }
        clipboard_matches.push(ClipboardMatchEvidence {
            document_start_byte: document_tokens[candidate.document_start].start,
            document_end_byte: document_tokens[candidate.document_start + candidate.length - 1].end,
            clipboard_id,
            word_count: candidate.length,
        });
    }
    clipboard_matches.sort_by_key(|evidence| evidence.document_start_byte);

    let observed_words = document_used.iter().filter(|used| **used).count();
    let clipboard_words = clipboard_used.iter().filter(|used| **used).count();
    let total_words = document_tokens.len();
    let percent = |count: usize| {
        if total_words == 0 {
            0.0
        } else {
            count as f64 * 100.0 / total_words as f64
        }
    };
    let spans = build_spans(
        document,
        &document_tokens,
        &document_used,
        &clipboard_used,
        &document_segments,
        &document_clipboards,
    );

    Ok(Alignment {
        coverage: CoverageSummary {
            total_document_words: total_words,
            observed_as_typed_words: observed_words,
            observed_on_clipboard_words: clipboard_words,
            not_observed_as_typed_words: total_words - observed_words - clipboard_words,
            typed_percent: percent(observed_words),
            clipboard_percent: percent(clipboard_words),
            observed_evidence_percent: percent(observed_words + clipboard_words),
        },
        spans,
        matches: accepted,
        clipboard_matches,
    })
}

fn build_spans(
    document: &str,
    tokens: &[Token],
    typed_used: &[bool],
    clipboard_used: &[bool],
    typed_evidence: &[BTreeSet<usize>],
    clipboard_evidence: &[BTreeSet<String>],
) -> Vec<DocumentSpan> {
    if document.is_empty() {
        return Vec::new();
    }
    if tokens.is_empty() {
        return vec![DocumentSpan {
            start_byte: 0,
            end_byte: document.len(),
            status: EvidenceStatus::NotObservedAsTyped,
            text: document.to_owned(),
            typed_segment_indexes: Vec::new(),
            clipboard_ids: Vec::new(),
        }];
    }

    let mut spans = Vec::new();
    let mut start = 0;
    let mut current_status = evidence_status(typed_used[0], clipboard_used[0]);
    let mut segment_indexes = typed_evidence[0].clone();
    let mut clipboard_ids = clipboard_evidence[0].clone();
    for token_index in 1..tokens.len() {
        let status = evidence_status(typed_used[token_index], clipboard_used[token_index]);
        if status == current_status {
            segment_indexes.extend(typed_evidence[token_index].iter().copied());
            clipboard_ids.extend(clipboard_evidence[token_index].iter().cloned());
            continue;
        }
        let end = tokens[token_index].start;
        spans.push(DocumentSpan {
            start_byte: start,
            end_byte: end,
            status: current_status,
            text: document[start..end].to_owned(),
            typed_segment_indexes: segment_indexes.iter().copied().collect(),
            clipboard_ids: clipboard_ids.iter().cloned().collect(),
        });
        start = end;
        current_status = status;
        segment_indexes = typed_evidence[token_index].clone();
        clipboard_ids = clipboard_evidence[token_index].clone();
    }
    spans.push(DocumentSpan {
        start_byte: start,
        end_byte: document.len(),
        status: current_status,
        text: document[start..].to_owned(),
        typed_segment_indexes: segment_indexes.iter().copied().collect(),
        clipboard_ids: clipboard_ids.iter().cloned().collect(),
    });
    spans
}

fn evidence_status(typed: bool, clipboard: bool) -> EvidenceStatus {
    if typed {
        EvidenceStatus::ObservedAsTyped
    } else if clipboard {
        EvidenceStatus::ObservedOnClipboard
    } else {
        EvidenceStatus::NotObservedAsTyped
    }
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, character) in text.char_indices() {
        if character.is_alphanumeric() {
            start.get_or_insert(index);
        } else if let Some(token_start) = start.take() {
            tokens.push(Token {
                normalized: text[token_start..index].to_lowercase(),
                start: token_start,
                end: index,
            });
        }
    }
    if let Some(token_start) = start {
        tokens.push(Token {
            normalized: text[token_start..].to_lowercase(),
            start: token_start,
            end: text.len(),
        });
    }
    tokens
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::json;

    use super::*;

    fn jsonl(keys: &[(Option<String>, u16, u64, Option<String>)]) -> String {
        let mut lines = Vec::new();
        lines.push(
            serde_json::to_string(&Event {
                id: 1,
                time_ns: 1,
                kind: EventType::RecorderStarted,
                app: None,
                data: json!({"format_version": 2}),
            })
            .unwrap(),
        );
        for (offset, (app, keycode, flags, text)) in keys.iter().enumerate() {
            lines.push(
                serde_json::to_string(&Event {
                    id: offset as u64 + 2,
                    time_ns: offset as u64 + 2,
                    kind: EventType::KeyDown,
                    app: app.clone(),
                    data: serde_json::to_value(KeyData {
                        keycode: *keycode,
                        flags: *flags,
                        text: text.clone(),
                        key: None,
                    })
                    .unwrap(),
                })
                .unwrap(),
            );
        }
        lines.join("\n")
    }

    fn type_keys(app: &str, text: &str) -> Vec<(Option<String>, u16, u64, Option<String>)> {
        text.chars()
            .map(|character| (Some(app.to_owned()), 0, 0, Some(character.to_string())))
            .collect()
    }

    #[test]
    fn identifies_an_unobserved_middle_passage() {
        let app = "com.apple.TextEdit";
        let mut keys = type_keys(app, "Opening words were typed. ");
        keys.push((Some(app.to_owned()), 9, COMMAND_FLAG, Some("v".to_owned())));
        keys.extend(type_keys(app, " Closing words were typed."));
        let report = analyze_reader(
            Cursor::new(jsonl(&keys)),
            "Opening words were typed. This entire middle passage arrived elsewhere. Closing words were typed.",
            AnalyzeConfig {
                app: Some(app.to_owned()),
                min_words: 2,
            },
        )
        .unwrap();

        assert_eq!(report.typed_segments.len(), 2);
        assert_eq!(report.coverage.observed_as_typed_words, 8);
        assert!(report.spans.iter().any(|span| {
            span.status == EvidenceStatus::NotObservedAsTyped
                && span.text.contains("entire middle passage")
        }));
    }

    #[test]
    fn applies_backspace_before_matching() {
        let app = "com.apple.TextEdit";
        let mut keys = type_keys(app, "The quik");
        keys.push((Some(app.to_owned()), 51, 0, None));
        keys.extend(type_keys(app, "ck fox"));
        let report = analyze_reader(
            Cursor::new(jsonl(&keys)),
            "The quick fox",
            AnalyzeConfig {
                app: Some(app.to_owned()),
                min_words: 1,
            },
        )
        .unwrap();
        assert_eq!(report.typed_segments[0].text, "The quick fox");
        assert_eq!(report.coverage.typed_percent, 100.0);
    }

    #[test]
    fn automatically_selects_the_app_with_most_text_input() {
        let mut keys = type_keys("com.apple.TextEdit", "actual document words");
        keys.extend(type_keys("com.apple.Terminal", "ls"));
        let report = analyze_reader(
            Cursor::new(jsonl(&keys)),
            "actual document words",
            AnalyzeConfig {
                app: None,
                min_words: 2,
            },
        )
        .unwrap();
        assert_eq!(report.target_app.as_deref(), Some("com.apple.TextEdit"));
        assert_eq!(report.coverage.typed_percent, 100.0);
    }
}
