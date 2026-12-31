#!/usr/bin/env python3
"""Run a labeled retrieval A/B on a temporary Vault. No personal data is read."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('flock_memory', type=Path)
    parser.add_argument('--history-fixture', type=Path, help='Path to the retrieval_fixture example binary')
    parser.add_argument('--embedding-config', type=Path)
    parser.add_argument('--cases', type=Path, default=Path(__file__).with_name('memory-retrieval-cases.json'))
    args = parser.parse_args()
    corpus = json.loads(args.cases.read_text(encoding='utf-8'))
    binary = args.flock_memory.resolve()
    env = {k: v for k, v in os.environ.items() if k not in {'FLOCK_MEMORY_DIR', 'FLOCK_SESSIONGRAPH_DB'}}
    with tempfile.TemporaryDirectory(prefix='flock-retrieval-eval-') as tmp:
        home = Path(tmp) / 'home'
        if args.history_fixture:
            subprocess.run([args.history_fixture.resolve(), home], env=env, check=True,
                           input=json.dumps(corpus['notes']).encode())

        def run(*command):
            return json.loads(subprocess.check_output([binary, '--flock-home', home, *command], env=env))
        workspace = run('project-id', '/eval/one/api')['workspace']
        for key, body in ([] if args.history_fixture else corpus['notes']):
            run('save', '--id', key, '--scope', 'workspace', '--workspace', workspace,
                '--type', 'project', '--content', body, '--json')

        def score():
            hit1 = hit5 = positives = false_positives = negatives = 0
            failures, modes, elapsed = [], set(), []
            for query, expected in corpus['queries']:
                start = time.monotonic()
                response = run('search', query, '--workspace', '/eval/one/api', '--limit', '5',
                               *(['--history'] if args.history_fixture else []))
                elapsed.append(round((time.monotonic() - start) * 1000, 2))
                if args.history_fixture:
                    response = response['history']
                    ids = [card['sessionId'] for card in response['cards']]
                else:
                    ids = [note['id'] for note in response['notes']]
                modes.add(response['retrieval'])
                if expected is None:
                    negatives += 1
                    false_positives += bool(ids)
                    if ids:
                        failures.append([query, 'no match', ids])
                else:
                    positives += 1
                    hit1 += ids[:1] == [expected]
                    hit5 += expected in ids
                    if ids[:1] != [expected]:
                        failures.append([query, expected, ids])
            return dict(hit_at_1=hit1, hit_at_5=hit5, positives=positives,
                        false_positives=false_positives, negatives=negatives,
                        retrieval_modes=sorted(modes), median_cli_ms=round(statistics.median(elapsed), 2),
                        p95_cli_ms=sorted(elapsed)[(len(elapsed) * 95 + 99) // 100 - 1], failures=failures)

        results = {'hash_fts' if args.history_fixture else 'lexical': score()}
        if args.embedding_config:
            config = json.loads(args.embedding_config.read_bytes())
            if args.history_fixture:
                config['history_workspaces'] = ['/eval/one/api']
            (home / 'memory').mkdir(exist_ok=True)
            (home / 'memory' / 'embedding.json').write_text(json.dumps(config))
            for _ in range(128):
                if args.history_fixture:
                    more = run('embed-backfill', '--history')['more']
                else:
                    more = run('embed-backfill')['pending']
                if not more:
                    break
            else:
                raise RuntimeError('Backfill did not complete')
            results['hybrid'] = score()
            if results['hybrid']['retrieval_modes'] != ['hybrid']:
                raise RuntimeError('Some model queries degraded during the benchmark')
        print(json.dumps(results, ensure_ascii=False, indent=2))

if __name__ == '__main__':
    main()
