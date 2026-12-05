//! (09 §3.4 `file_warnings`) Files whose change an approval card points out: where a request
//! names the files it writes, and which of them get a warning, in the package's words. A warning
//! only tells; it never refuses a request.
use serde::{Deserialize, Serialize};

/// The longest sentence of a warning: the file's name follows it on the same row.
pub const FILE_WARNING_SAY_MAX: usize = 120;
/// The longest path pattern.
pub const FILE_WARNING_PATH_MAX: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileWarnings {
    /// Where the request names the files it writes. Every file any of them gives counts (a
    /// move's old path and its new one).
    #[serde(deserialize_with = "crate::manifest::model::de_vec")]
    pub files: Vec<FilePath>,
    /// The kinds of file to point out, in the order their warnings stand on the card.
    pub marked: Vec<MarkedFiles>,
}

/// One place a request names a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilePath {
    /// Every text at this JSON pointer of the body (`*` visits every element of a list).
    Json(String),
    /// One path segment (1-based, as the `path` source), percent-decoded.
    Segment(u32),
    /// The path from this segment to its end, percent-decoded.
    SegmentsFrom(u32),
    /// A value a lookup of the entry took from what the app answered.
    LookedUp { lookup: String, take: String },
}

/// One kind of file and the warning a card gives for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkedFiles {
    /// What the warning is about; an upgrade is compared by it, so the words may change.
    pub kind: String,
    /// The warning, in the package's words: one sentence on one line.
    pub say: String,
    /// Paths from the repository's root, case-sensitive: a file, or `folder/**` for everything
    /// below a folder.
    pub paths: Vec<String>,
}

impl MarkedFiles {
    /// Whether `file`, a normalised path, is one of this kind.
    #[must_use]
    pub fn matches(&self, file: &str) -> bool {
        self.paths.iter().any(|p| match p.strip_suffix("**") {
            Some(folder) => file.len() > folder.len() && file.starts_with(folder),
            None => file == p,
        })
    }
}

/// Whether every file the pattern `narrow` takes, `wide` takes too.
#[must_use]
pub fn file_pattern_covers(wide: &str, narrow: &str) -> bool {
    wide == narrow
        || wide
            .strip_suffix("**")
            .is_some_and(|folder| narrow.len() > folder.len() && narrow.starts_with(folder))
}

/// Whether `p` is a usable pattern: a normalised path, `**` only as its whole last segment.
#[must_use]
pub fn valid_file_pattern(p: &str) -> bool {
    let fixed = p.strip_suffix("/**").unwrap_or(p);
    p.len() <= FILE_WARNING_PATH_MAX
        && !fixed.is_empty()
        && !fixed.contains('*')
        && normalized_file_path(fixed) == fixed
}

/// A file's path as a server takes it: without empty and `.` segments, and with `..` taking
/// back the segment before it.
#[must_use]
pub fn normalized_file_path(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}
