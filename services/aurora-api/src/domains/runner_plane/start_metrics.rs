//! Metrics of how long computers take to start (docs/15 §Observability). Record a finished start
//! only after the transaction that set its outcome committed. No ids in labels.

use aurora_db::repo::sandbox_starts::FinishedStart;

pub fn record(start: Option<FinishedStart>) {
    let Some(s) = start else {
        return;
    };
    metrics::counter!("aurora_sandbox_starts_total",
        "backend" => s.backend.clone(), "outcome" => s.outcome)
    .increment(1);
    if s.outcome != "ready" {
        return;
    }
    let first_boot = if s.first_boot { "true" } else { "false" };
    metrics::histogram!("aurora_sandbox_start_seconds",
        "backend" => s.backend.clone(), "first_boot" => first_boot)
    .record(s.total_secs);
    for (phase, secs) in s.phases {
        metrics::histogram!("aurora_sandbox_start_phase_seconds",
            "backend" => s.backend.clone(), "phase" => phase)
        .record(secs);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use metrics_exporter_prometheus::PrometheusBuilder;

    fn render(start: FinishedStart) -> String {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || record(Some(start)));
        handle.render()
    }

    fn start(outcome: &'static str) -> FinishedStart {
        FinishedStart {
            backend: "kubernetes".to_owned(),
            first_boot: true,
            outcome,
            total_secs: 18.0,
            phases: vec![("claimed".to_owned(), 2.0)],
        }
    }

    #[test]
    fn a_ready_start_is_counted_and_timed() {
        let text = render(start("ready"));
        for part in [
            "aurora_sandbox_starts_total{backend=\"kubernetes\",outcome=\"ready\"} 1",
            "aurora_sandbox_start_seconds_count{backend=\"kubernetes\",first_boot=\"true\"} 1",
            "aurora_sandbox_start_phase_seconds_count{backend=\"kubernetes\",phase=\"claimed\"} 1",
        ] {
            assert!(text.contains(part), "{part} missing in:\n{text}");
        }
    }

    #[test]
    fn another_outcome_is_counted_only() {
        let text = render(start("failed"));
        assert!(text.contains("outcome=\"failed\""), "{text}");
        assert!(!text.contains("aurora_sandbox_start_seconds"), "{text}");
        assert!(
            !text.contains("aurora_sandbox_start_phase_seconds"),
            "{text}"
        );
    }
}
