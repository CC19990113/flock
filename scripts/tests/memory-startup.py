#!/usr/bin/env python3
"""Check complete rule delivery and warm loopback latency on a disposable Vault."""
import argparse
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
from urllib.parse import urlencode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--embedding-config', type=Path, help='Also time warm searches with a local model')
    args = parser.parse_args()
    env = {k: v for k, v in os.environ.items() if not k.startswith('FLOCK_')}
    with tempfile.TemporaryDirectory(prefix='flock-startup-') as home:
        cli = [args.binary.resolve(), '--flock-home', home]
        rules = {}
        for i in range(100):
            workspace = f'/eval/team-{i}/api'
            body = f'发布前必须运行 deploy-check-{i:03d}。'
            rules[workspace] = (f'rule-{i}', body)
            subprocess.run([*cli, 'save', '--scope', 'workspace', '--workspace', workspace,
                            '--type', 'project', '--id', f'rule-{i}', '--content', body],
                           env=env, check=True, stdout=subprocess.DEVNULL)
        subprocess.run([*cli, 'save', '--scope', 'global', '--type', 'project', '--draft',
                        '--id', 'draft', '--content', 'Skip deploy-check'],
                       env=env, check=True, stdout=subprocess.DEVNULL)
        if args.embedding_config:
            config = json.loads(args.embedding_config.read_bytes())
            config.update(background=False, history_workspaces=[])
            (Path(home) / 'memory' / 'embedding.json').write_text(json.dumps(config))
            for _ in range(10):
                report = json.loads(subprocess.check_output([*cli, 'embed-backfill'], env=env))
                if not report['pending']:
                    break
            else:
                raise RuntimeError('Incomplete model backfill')
        token = secrets.token_hex(16)
        server = subprocess.Popen([*cli, 'serve', '--port', '0', '--token', token], env=env,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            port = json.loads(server.stdout.readline())['port']
            client = http.client.HTTPConnection('127.0.0.1', port, timeout=10)

            def get(route, **params):
                path = '/api/v1/sessiongraph/' + route + '?' + urlencode(params)
                client.request('GET', path, headers={'Authorization': 'Bearer ' + token})
                response = client.getresponse()
                if response.status != 200:
                    raise RuntimeError(response.read())
                return json.loads(response.read())

            result = {}
            for route, params in [('context', {'adaptive': 'true', 'max_tokens': 256}),
                                  ('vault-search', {'query': 'deploy-check'})]:
                get(route, workspace=next(iter(rules)), **params)
                elapsed = []
                for workspace, (key, body) in rules.items():
                    start = time.monotonic()
                    reply = get(route, workspace=workspace, **params)
                    elapsed.append((time.monotonic() - start) * 1000)
                    if route == 'context':
                        valid = (reply['note_ids'] == [key] and not reply['truncated']
                                 and body in reply['context'] and reply['context'].count('deploy-check') == 1)
                    else:
                        mode = 'hybrid' if args.embedding_config else 'lexical'
                        valid = (reply['retrieval'] == mode and [note['id'] for note in reply['notes']] == [key])
                    if not valid:
                        raise RuntimeError(f'Unexpected {route} result for {workspace}: {reply}')
                result[route] = dict(passed=len(elapsed), p95_ms=round(sorted(elapsed)[94], 2))
            client.close()
            print(json.dumps(result))
        finally:
            server.stdin.close()
            try:
                if server.wait(timeout=10):
                    raise RuntimeError('Sidecar failed')
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
                raise


if __name__ == '__main__':
    main()
