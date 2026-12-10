"""The harden baseline comparison flags a regression above the threshold and only on a known machine."""

import contextlib
import importlib.util
import io
import json
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

BASELINES = {
    "threshold_pct": 20,
    "min_abs_ms": 500,
    "machines": {
        "box": {"features": "full", "repos": {"big": {"scan_ms": 10000, "git_build_ms": 2000}}},
    },
}


def load_script() -> ModuleType:
    """Load scripts/harden_baseline.py as a module."""
    root = Path(__file__).resolve().parents[2]
    spec = importlib.util.spec_from_file_location("harden_baseline", root / "scripts/harden_baseline.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CompareTests(unittest.TestCase):
    """A run is judged against the baseline of its own machine class."""

    def setUp(self) -> None:
        self.module = load_script()
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.baselines = Path(self.dir.name) / "baselines.json"
        self.baselines.write_text(json.dumps(BASELINES))

    def run_main(self, scan_ms: int, build_ms: int, *extra: str, machine: str = "box") -> tuple[int, str]:
        results = Path(self.dir.name) / "results.ndjson"
        record = {"repo_name": "big", "scan_elapsed_ms": scan_ms, "git_history": {"build_ms": build_ms}}
        results.write_text(json.dumps(record) + "\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = self.module.main(
                [str(results), "--baselines", str(self.baselines), "--machine", machine, "--features", "full", *extra]
            )
        return status, out.getvalue()

    def test_a_regression_above_twenty_percent_is_flagged(self) -> None:
        status, out = self.run_main(12500, 2000)
        self.assertIn("REGRESSION big: scan 12500 ms vs baseline 10000 ms (+25%", out)
        self.assertEqual(status, 0)

    def test_strict_fails_on_a_regression(self) -> None:
        status, _ = self.run_main(12500, 2000, "--strict")
        self.assertEqual(status, 1)

    def test_ten_percent_is_not_flagged(self) -> None:
        status, out = self.run_main(11000, 2200, "--strict")
        self.assertNotIn("REGRESSION", out)
        self.assertIn("1 of 1 repositories compared", out)
        self.assertEqual(status, 0)

    def test_the_build_time_is_judged_too(self) -> None:
        _, out = self.run_main(10000, 3000)
        self.assertIn("REGRESSION big: git-history build 3000 ms", out)

    def test_a_sub_floor_excess_is_not_flagged(self) -> None:
        baselines = json.loads(self.baselines.read_text())
        baselines["machines"]["box"]["repos"]["big"] = {"scan_ms": 300, "git_build_ms": 60}
        self.baselines.write_text(json.dumps(baselines))
        status, out = self.run_main(600, 120, "--strict")
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_an_unknown_machine_prints_a_candidate_and_passes(self) -> None:
        status, out = self.run_main(99999, 99999, "--strict", machine="elsewhere")
        self.assertNotIn("REGRESSION", out)
        self.assertIn("not compared", out)
        self.assertEqual(json.loads(out[out.index("{") :])["elsewhere"]["repos"]["big"]["scan_ms"], 99999)
        self.assertEqual(status, 0)

    def test_the_committed_baselines_cover_the_ci_repositories(self) -> None:
        committed = json.loads(self.module.DEFAULT_BASELINES.read_text())
        repos = committed["machines"]["github-ubuntu-latest"]["repos"]
        self.assertEqual(
            sorted(repos), ["django", "gin", "react", "requests", "ripgrep", "ripgrep-shallow", "tokio", "typescript"]
        )


PHASE_BASELINES = {
    "threshold_pct": 20,
    "min_abs_ms": 500,
    "machines": {
        "box": {
            "features": "full",
            "repos": {"big": {"scan_ms": 10000, "rescan_ms": 4000, "phase.extract.millis": 6000}},
        },
    },
}


class PhaseTests(unittest.TestCase):
    """Per-phase and warm-rescan times are read from a record and judged by the scan's rules."""

    def setUp(self) -> None:
        self.module = load_script()
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.baselines = Path(self.dir.name) / "baselines.json"
        self.baselines.write_text(json.dumps(PHASE_BASELINES))
        self.results = Path(self.dir.name) / "results.ndjson"

    def record(self, rescan_ms: int, extract_ms: int) -> dict[str, object]:
        return {
            "repo_name": "big",
            "scan_elapsed_ms": 10000,
            "rescan_elapsed_ms": rescan_ms,
            "phases": [
                {"phase": "candidates", "millis": 900, "peak_bytes": 5},
                {"phase": "extract", "millis": extract_ms, "peak_bytes": 7},
            ],
        }

    def run_main(self, record: dict[str, object], machine: str = "box") -> str:
        self.results.write_text(json.dumps(record) + "\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.module.main(
                [str(self.results), "--baselines", str(self.baselines), "--machine", machine, "--features", "full"]
            )
        return out.getvalue()

    def test_measurements_read_rescan_and_every_phase(self) -> None:
        self.results.write_text(json.dumps(self.record(4100, 6100)) + "\n")
        self.assertEqual(
            self.module.measurements(self.results)["big"],
            {"scan_ms": 10000, "rescan_ms": 4100, "phase.candidates.millis": 900, "phase.extract.millis": 6100},
        )

    def test_a_record_without_phases_still_reads(self) -> None:
        self.results.write_text(json.dumps({"repo_name": "big", "scan_elapsed_ms": 5}) + "\n")
        self.assertEqual(self.module.measurements(self.results)["big"], {"scan_ms": 5})

    def test_a_slow_rescan_is_flagged(self) -> None:
        out = self.run_main(self.record(5200, 6000))
        self.assertIn("REGRESSION big: warm rescan 5200 ms vs baseline 4000 ms (+30%", out)

    def test_a_slow_phase_is_flagged_by_name(self) -> None:
        out = self.run_main(self.record(4000, 8000))
        self.assertIn("REGRESSION big: phase extract 8000 ms vs baseline 6000 ms (+33%", out)
        self.assertNotIn("warm rescan", out)

    def test_a_phase_the_baseline_does_not_list_is_not_judged(self) -> None:
        out = self.run_main(self.record(4000, 6000))
        self.assertNotIn("REGRESSION", out)

    def test_the_candidate_entry_carries_the_new_keys(self) -> None:
        out = self.run_main(self.record(4100, 6100), machine="elsewhere")
        repo = json.loads(out[out.index("{") :])["elsewhere"]["repos"]["big"]
        self.assertEqual(repo["rescan_ms"], 4100)
        self.assertEqual(repo["phase.extract.millis"], 6100)


RESOURCE_BASELINES = {
    "threshold_pct": 20,
    "min_abs_ms": 500,
    "min_abs_mb": 256,
    "machines": {
        "box": {
            "features": "full",
            "repos": {"big": {"peak_rss_mb": 4000, "scan_sys_ms": 20000, "rescan_user_ms": 3000}},
        },
    },
}


class ResourceTests(unittest.TestCase):
    """Peak RSS and CPU seconds are read from a record, converted, and judged in their own unit."""

    def setUp(self) -> None:
        self.module = load_script()
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.baselines = Path(self.dir.name) / "baselines.json"
        self.baselines.write_text(json.dumps(RESOURCE_BASELINES))
        self.results = Path(self.dir.name) / "results.ndjson"

    def record(self, rss_mb: int, sys_secs: float) -> dict[str, object]:
        return {
            "repo_name": "big",
            "scan_elapsed_ms": 10000,
            "peak_rss_bytes": rss_mb * 1024 * 1024,
            "scan_cpu": {"user": 30.0, "sys": sys_secs},
            "rescan_cpu": {"user": 2.5, "sys": 0.25},
        }

    def run_main(self, record: dict[str, object], machine: str = "box") -> str:
        self.results.write_text(json.dumps(record) + "\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.module.main(
                [str(self.results), "--baselines", str(self.baselines), "--machine", machine, "--features", "full"]
            )
        return out.getvalue()

    def test_measurements_convert_cpu_seconds_and_rss_bytes(self) -> None:
        self.results.write_text(json.dumps(self.record(4096, 21.5)) + "\n")
        self.assertEqual(
            self.module.measurements(self.results)["big"],
            {
                "scan_ms": 10000,
                "peak_rss_mb": 4096,
                "scan_user_ms": 30000,
                "scan_sys_ms": 21500,
                "rescan_user_ms": 2500,
                "rescan_sys_ms": 250,
            },
        )

    def test_a_record_without_resources_still_reads(self) -> None:
        self.results.write_text(json.dumps({"repo_name": "big", "scan_elapsed_ms": 5, "scan_cpu": None}) + "\n")
        self.assertEqual(self.module.measurements(self.results)["big"], {"scan_ms": 5})

    def test_a_memory_rise_is_flagged_in_megabytes(self) -> None:
        out = self.run_main(self.record(5000, 20.0))
        self.assertIn("REGRESSION big: peak RSS 5000 MB vs baseline 4000 MB (+25%", out)

    def test_a_memory_rise_under_the_floor_is_not_flagged(self) -> None:
        baselines = json.loads(self.baselines.read_text())
        baselines["machines"]["box"]["repos"]["big"] = {"peak_rss_mb": 500}
        self.baselines.write_text(json.dumps(baselines))
        self.assertNotIn("REGRESSION", self.run_main(self.record(700, 1.0)))

    def test_system_cpu_is_flagged_by_name(self) -> None:
        out = self.run_main(self.record(4000, 30.0))
        self.assertIn("REGRESSION big: scan system CPU 30000 ms vs baseline 20000 ms (+50%", out)

    def test_the_candidate_entry_carries_the_resource_keys(self) -> None:
        out = self.run_main(self.record(4096, 21.5), machine="elsewhere")
        repo = json.loads(out[out.index("{") :])["elsewhere"]["repos"]["big"]
        self.assertEqual(repo["peak_rss_mb"], 4096)
        self.assertEqual(repo["scan_sys_ms"], 21500)


class VerbTests(unittest.TestCase):
    """The verb pass's timings are judged per repository and golden case, and its wrong answers are named."""

    def setUp(self) -> None:
        self.module = load_script()
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.baselines = Path(self.dir.name) / "baselines.json"
        baselines = {
            "threshold_pct": 20,
            "min_abs_ms": 500,
            "verbs": {"threshold_pct": 50, "min_abs_us": 2000},
            "machines": {
                "box": {
                    "features": "full",
                    "repos": {"big": {"scan_ms": 10000}},
                    "verbs": {"basemind": {"code_symbols:exact": {"p50_us": 1000, "p95_us": 4000}}},
                }
            },
        }
        self.baselines.write_text(json.dumps(baselines))

    def run_main(self, verbs: list[dict], *extra: str, machine: str = "box") -> tuple[int, str]:
        results = Path(self.dir.name) / "results.ndjson"
        results.write_text(json.dumps({"repo_name": "big", "scan_elapsed_ms": 10000}) + "\n")
        verb_file = Path(self.dir.name) / "verbs.ndjson"
        verb_file.write_text(json.dumps({"repo_name": "basemind", "verbs": verbs}) + "\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = self.module.main(
                [
                    str(results),
                    "--baselines",
                    str(self.baselines),
                    "--machine",
                    machine,
                    "--features",
                    "full",
                    "--verbs",
                    str(verb_file),
                    *extra,
                ]
            )
        return status, out.getvalue()

    @staticmethod
    def verb(p50: int, p95: int, status: str = "pass", calls: int = 16, notes: list[str] | None = None) -> dict:
        return {
            "label": "code_symbols:exact",
            "status": status,
            "calls": calls,
            "p50_us": p50,
            "p95_us": p95,
            "notes": notes or [],
        }

    def test_a_percentile_past_the_threshold_and_the_floor_is_flagged(self) -> None:
        status, out = self.run_main([self.verb(1000, 7000)], "--strict")
        self.assertIn("REGRESSION basemind: code_symbols:exact p95 7000 us vs baseline 4000 us (+75%", out)
        self.assertNotIn("p50", out)
        self.assertEqual(status, 1)

    def test_a_rise_under_the_floor_is_not_flagged(self) -> None:
        status, out = self.run_main([self.verb(2500, 4500)], "--strict")
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_a_skipped_case_carries_no_timing(self) -> None:
        status, out = self.run_main([self.verb(0, 0, status="skipped", calls=0)], "--strict")
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_a_wrong_answer_is_named_with_its_notes(self) -> None:
        _, out = self.run_main([self.verb(1000, 4000, status="fail", notes=["missing a.rs:3"])])
        self.assertIn("VERB FAILURE basemind: code_symbols:exact: missing a.rs:3", out)

    def test_an_unknown_machine_prints_the_measured_cases_as_a_candidate(self) -> None:
        _, out = self.run_main([self.verb(1200, 3000)], machine="elsewhere")
        candidate = json.loads(out[out.rindex('{\n  "verbs"') :])
        self.assertEqual(candidate["verbs"]["basemind"]["code_symbols:exact"], {"p50_us": 1200, "p95_us": 3000})

    def test_the_gate_tolerates_a_warned_rise_and_fails_a_larger_one(self) -> None:
        status, out = self.run_main([self.verb(1000, 7000)], "--gate-verbs")
        self.assertIn("REGRESSION basemind: code_symbols:exact p95", out)
        self.assertNotIn("harden verb gate", out)
        self.assertEqual(status, 0)
        status, out = self.run_main([self.verb(1000, 9000)], "--gate-verbs")
        self.assertIn("::error title=harden verb gate::basemind: code_symbols:exact p95 9000 us", out)
        self.assertEqual(status, 1)

    def test_the_gate_fails_a_wrong_answer_and_is_off_without_the_flag(self) -> None:
        wrong = self.verb(1000, 4000, status="fail", notes=["panicked"])
        status, out = self.run_main([wrong], "--gate-verbs")
        self.assertIn("::error title=harden verb gate::basemind: code_symbols:exact: panicked", out)
        self.assertEqual(status, 1)
        status, _ = self.run_main([wrong])
        self.assertEqual(status, 0)
        status, _ = self.run_main([self.verb(1000, 9000)])
        self.assertEqual(status, 0)

    def test_the_committed_baselines_name_the_verb_thresholds(self) -> None:
        committed = json.loads(self.module.DEFAULT_BASELINES.read_text())
        self.assertEqual(sorted(committed["verbs"]), ["gate_pct", "min_abs_us", "threshold_pct"])
        self.assertGreater(committed["verbs"]["gate_pct"], committed["verbs"]["threshold_pct"])


class SweepTests(unittest.TestCase):
    """The concurrency sweep's throughput is judged only against an entry that records it."""

    def setUp(self) -> None:
        self.module = load_script()
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = Path(self.dir.name)

    def run_main(self, machine_entry: dict, stats: dict, machine: str = "box") -> tuple[int, str]:
        baselines = {
            "threshold_pct": 20,
            "min_abs_ms": 500,
            "sweeps": {"threshold_pct": 30},
            "machines": {"box": {"features": "full", "repos": {"big": {"scan_ms": 10000}}, **machine_entry}},
        }
        (self.root / "baselines.json").write_text(json.dumps(baselines))
        (self.root / "results.ndjson").write_text(json.dumps({"repo_name": "big", "scan_elapsed_ms": 10000}) + "\n")
        (self.root / "concurrency.json").write_text(json.dumps({"stats": stats}))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = self.module.main(
                [
                    str(self.root / "results.ndjson"),
                    "--baselines",
                    str(self.root / "baselines.json"),
                    "--machine",
                    machine,
                    "--features",
                    "full",
                    "--sweep",
                    str(self.root / "concurrency.json"),
                    "--strict",
                ]
            )
        return status, out.getvalue()

    def test_a_throughput_drop_past_the_threshold_is_flagged(self) -> None:
        status, out = self.run_main(
            {"sweeps": {"concurrency": {"calls_per_s": 100}}}, {"calls": 3000, "seconds": 60}
        )
        self.assertIn("REGRESSION concurrency sweep: calls_per_s 50 vs baseline 100 (-50%", out)
        self.assertEqual(status, 1)

    def test_a_drop_within_the_threshold_passes(self) -> None:
        status, out = self.run_main(
            {"sweeps": {"concurrency": {"calls_per_s": 100}}}, {"calls": 4800, "seconds": 60}
        )
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_an_entry_without_sweeps_compares_nothing(self) -> None:
        status, out = self.run_main({}, {"calls": 1, "seconds": 60})
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_an_empty_sweeps_object_compares_nothing(self) -> None:
        status, out = self.run_main({"sweeps": {}}, {"calls": 1, "seconds": 60})
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_a_record_without_seconds_measures_nothing(self) -> None:
        status, out = self.run_main({"sweeps": {"concurrency": {"calls_per_s": 100}}}, {"calls": 10})
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(status, 0)

    def test_an_unknown_machine_prints_the_measured_sweep_as_a_candidate(self) -> None:
        _, out = self.run_main({}, {"calls": 3000, "seconds": 60}, machine="elsewhere")
        candidate = json.loads(out[out.rindex('{\n  "sweeps"') :])
        self.assertEqual(candidate["sweeps"]["concurrency"], {"calls_per_s": 50.0})


class CommittedBaselinesTests(unittest.TestCase):
    """Every machine entry of the committed file carries the per-verb and sweep slots, empty until recorded."""

    def test_every_machine_has_verbs_and_sweeps_objects(self) -> None:
        committed = json.loads(load_script().DEFAULT_BASELINES.read_text())
        self.assertIn("threshold_pct", committed["sweeps"])
        for label, entry in committed["machines"].items():
            with self.subTest(machine=label):
                self.assertIsInstance(entry["verbs"], dict)
                self.assertIsInstance(entry["sweeps"], dict)


if __name__ == "__main__":
    unittest.main()
