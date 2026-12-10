"""Statistical gates must not pass on missing device facts or mismatched conditions."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location('m0_report', Path(__file__).parents[1] / 'm0' / 'report.py')
REPORT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(REPORT)


class M0ReportTests(unittest.TestCase):
    def report(self, device_calls=1, count=30):
        return {'schema': 1, 'metadata': {'temperature': 'warm', 'build': 'fixture', 'route': 'adb'},
                'results': {'tree': {'samples': [
                    {'ms': i + 1, 'error': False, 'timed_out': i == count - 1,
                     'io': {'host_requests': 1, 'device_calls': device_calls}}
                    for i in range(count)]}}}

    def merged(self, source):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.json'
            path.write_text(json.dumps(source))
            return REPORT.merge([path])

    def test_unknown_device_io_and_insufficient_samples_never_pass(self):
        for report in [self.report(None), self.report(count=2)]:
            merged = self.merged(report)
            self.assertEqual(REPORT.compare(merged, merged)['tree']['gate'], 'unverified')

    def test_nearest_rank_timeout_denominator_and_gate(self):
        merged = self.merged(self.report())
        self.assertEqual(merged['results']['tree']['p95_ms'], 29)
        self.assertEqual(merged['results']['tree']['timeout_rate'], 1 / 30)
        self.assertEqual(REPORT.compare(merged, merged)['tree']['gate'], 'within_budget')
        changed = self.merged(self.report())
        changed['metadata']['route'] = 'wda'
        with self.assertRaises(ValueError):
            REPORT.compare(changed, merged)


if __name__ == '__main__':
    unittest.main()
