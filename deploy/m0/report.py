#!/usr/bin/env python3
"""Merge repeated runs of ONE configuration; optionally compare identical-I/O paths."""
import argparse
import json
import math
from pathlib import Path


def percentile(values, p):
    return sorted(values)[math.ceil(len(values) * p) - 1] if values else None


def merge(files):
    reports = [json.loads(Path(p).read_text()) for p in files]
    first = reports[0]
    if any(r['schema'] != 1 or r['metadata'] != first['metadata'] for r in reports):
        raise ValueError('Only identical metadata/configurations may be pooled')
    scenarios = sorted(set().union(*(r['results'] for r in reports)))
    out = {}
    for name in scenarios:
        samples = [s for r in reports for s in r['results'].get(name, {}).get('samples', [])]
        times = [s['ms'] for s in samples]
        cancelled = [s['cancel_to_host_idle_ms'] for s in samples if s.get('cancel_to_host_idle_ms') is not None]
        io = [s['io'] for s in samples]
        out[name] = {
            'n': len(samples), 'p50_ms': percentile(times, .5), 'p95_ms': percentile(times, .95),
            'timeout_rate': sum(s.get('timed_out', False) for s in samples) / len(samples) if samples else None,
            'error_rate': sum(s.get('error', False) for s in samples) / len(samples) if samples else None,
            'cancel_to_host_idle_p50_ms': percentile(cancelled, .5),
            'cancel_to_host_idle_p95_ms': percentile(cancelled, .95),
            'io_per_sample': io,
            'sample_requirement_met': len(samples) >= (5 if first['metadata']['temperature'] == 'cold' else 30),
            'status': 'measured' if samples else 'unverified',
        }
    return {'schema': 1, 'metadata': first['metadata'], 'results': out}


def compare(current, reference):
    # Build is intentionally different; every physical/page/route/configuration fact must match.
    def conditions(report):
        return {k: v for k, v in report['metadata'].items() if k != 'build'}
    if conditions(current) != conditions(reference):
        raise ValueError('Reference conditions differ; cannot compare')
    result = {}
    for name, new in current['results'].items():
        old = reference['results'].get(name, {})
        same_io = (new.get('io_per_sample') == old.get('io_per_sample')
                   and bool(new.get('io_per_sample'))
                   and all(s.get('device_calls') is not None for s in new['io_per_sample']))
        a, b = old.get('p95_ms'), new.get('p95_ms')
        limit = max(100, a * .1) if a is not None else None
        result[name] = {
            'same_observed_io': same_io, 'p95_delta_ms': b - a if a is not None and b is not None else None,
            'allowed_increment_ms': limit,
            'gate': ('within_budget' if b - a <= limit else 'regression')
                    if same_io and a is not None and b is not None
                    and new['sample_requirement_met'] and old['sample_requirement_met']
                    and name in ('screenshot', 'tree', 'tap_none', 'tap_screenshot', 'tap_elements', 'wait_appeared')
                    else 'unverified',
        }
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('files', nargs='+')
    parser.add_argument('--output', required=True)
    parser.add_argument('--reference', help='a previously merged report; same semantics must also be reviewed')
    args = parser.parse_args()
    report = merge(args.files)
    if args.reference:
        report['comparison'] = compare(report, json.loads(Path(args.reference).read_text()))
    Path(args.output).write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
