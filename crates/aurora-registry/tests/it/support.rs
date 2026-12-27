//! What several test modules share: the linter run over one manifest, the compiled snapshot of
//! a manifest and the tool list of the fallback fixtures.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use aurora_registry::index::Snapshot;
use aurora_registry::snapshot::{ActivePackage, compile};
use aurora_registry::{Manifest, Violation, validate};

/// What the parser or the linter refuses in `y`.
pub fn run(y: &str) -> Vec<Violation> {
    match Manifest::parse(y, "0.1.0") {
        Err(v) => v,
        Ok(m) => validate::manifest(&m),
    }
}

pub fn codes(y: &str) -> BTreeSet<&'static str> {
    run(y).iter().map(|v| v.code).collect()
}

/// `y` parsed, without the apps' `agent` sections.
pub fn manifest(y: &str) -> Manifest {
    let mut m = Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"));
    for a in &mut m.apps {
        a.agent = None;
    }
    m
}

pub fn snapshot(m: &Manifest) -> Snapshot {
    let p = ActivePackage {
        manifest: m.clone(),
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap()
}

/// The `tools` section of the store fixtures up to the last key of `other_changes`.
macro_rules! store_tools {
    () => {
        r#"    tools:
      read:
        items:
          - id: read_things
            name: Read things
            description: Things
            host: store.example.org
            path: "/api/v4/things/**"
            methods: [GET]
          - id: other_reads
            name: Other reads
            description: Any other read
            default: off
            fallback: true
            host: store.example.org
            path: "/api/v4/**"
            methods: [GET]
      write:
        items:
          - id: merge
            name: Merge
            description: Merge a thing
            host: store.example.org
            path: "/api/v4/things/*/merge"
            methods: [PUT]
            number_segments: [4]
          - id: other_changes
            name: Other changes
            description: Any other change
            approval: always
            fallback: true
"#
    };
}
pub(crate) use store_tools;
