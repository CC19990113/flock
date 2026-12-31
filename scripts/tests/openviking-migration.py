#!/usr/bin/env python3
"""Exercise OVPack v3 conversion and cutover against a disposable Vault."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile

CONVERTER = Path(__file__).resolve().parents[1] / 'openviking-to-flock.py'
BINARY = Path(sys.argv.pop(1)).resolve() if len(sys.argv) > 1 else Path('target/debug/flock-memory').resolve()
PREFIX = 'viking://user/test/memories'


def sha(data):
    return hashlib.sha256(data).hexdigest()


def make_pack(path, corrupt=False):
    files = {'preferences/语言.md': '请用简洁中文回复。', 'decisions/db.md': 'Use SQLite.',
             'decisions/.abstract.md': 'Derived text', 'preferences/info.json': '{}'}
    records = [{'record_id': 'r000001', 'level': 2, 'kind': 'file', 'path': 'decisions/db.md',
                'scalars': {'created_at': '2026-01-01T00:00:00Z', 'updated_at': 1767225601123}}]
    index = (json.dumps(records[0]) + '\n').encode()
    content = [dict(path=name, size=len(body.encode()), sha256=sha(body.encode()))
               for name, body in sorted(files.items())]
    manifest = dict(kind='openviking.ovpack', format_version=3, root={'name': 'data', 'uri': PREFIX},
                    entries=[dict(kind='file', **entry) for entry in content],
                    content_sha256=sha(json.dumps(content, ensure_ascii=False, sort_keys=True,
                                                 separators=(',', ':')).encode()),
                    index={'records': dict(path='_ovpack/index_records.jsonl', count=1, sha256=sha(index))})
    with zipfile.ZipFile(path, 'w') as archive:
        archive.writestr('data/_ovpack/manifest.json', json.dumps(manifest))
        archive.writestr('data/_ovpack/index_records.jsonl', index.replace(b'1123', b'1124') if corrupt else index)
        for name, body in files.items():
            archive.writestr('data/files/' + name, body)


class Migration(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.bundle = self.home / 'bundle.json'
        self.pack = self.home / 'source.ovpack'
        self.convert = [sys.executable, CONVERTER, self.pack, self.bundle,
                        '--prefix', PREFIX, '--project', '/one/app']
        make_pack(self.pack)

    def cli(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith('FLOCK_')}
        return json.loads(subprocess.check_output([BINARY, '--flock-home', self.home, *args], env=env))

    def test_export(self):
        result = json.loads(subprocess.check_output(self.convert))
        self.assertEqual(result, dict(exported=2, skipped_non_notes=2, unknown_timestamps=1))
        notes = json.loads(self.bundle.read_text())['notes']
        self.assertEqual(notes[0]['created_at_ms'], 1767225600000)
        self.assertEqual(notes[0]['updated_at_ms'], 1767225601123)
        self.assertEqual(notes[1]['updated_at_ms'], 0)
        self.assertEqual(notes[1]['uri'], PREFIX + '/preferences/语言.md')
        self.assertEqual(self.cli('import-viking', self.bundle)['insert'], 2)
        self.assertFalse((self.home / 'memory').exists())

    def test_review_cutover_and_rollback(self):
        subprocess.check_output(self.convert)
        def migrate(*args):
            return self.cli('import-viking', self.bundle, *args)
        def lookup(workspace):
            return self.cli('search', 'SQLite', '--workspace', workspace)['notes']
        plan = migrate()
        tag = plan['etag']
        self.assertEqual(migrate('--compare')['missing'], 2)
        self.assertEqual(migrate('--apply', tag)['insert'], 2)
        self.assertEqual(lookup('/one/app'), [])
        self.assertEqual(migrate('--compare')['matched'], 2)
        self.assertEqual(migrate('--publish', tag)['published'], 2)
        self.assertEqual(migrate('--publish', tag)['published'], 0)
        self.assertEqual(migrate('--compare')['matched'], 2)
        self.assertEqual(len(lookup('/one/app')), 1)
        self.assertEqual(lookup('/two/app'), [])
        target = self.home / 'memory' / plan['targets'][0]['path']
        original = target.read_bytes()
        target.write_bytes(original + b'local edit')
        self.assertEqual(migrate('--compare')['changed'], 1)
        target.write_bytes(original)
        self.assertEqual(migrate('--rollback', tag)['removed'], 2)
        self.assertEqual(lookup('/one/app'), [])
        self.assertEqual(migrate('--compare')['missing'], 2)

    def test_large_batch(self):
        count = int(os.environ.get('FLOCK_TEST_IMPORT_COUNT', '201'))
        notes = [dict(uri=f'{PREFIX}/decisions/{i}.md', title='Decision', kind='project',
                      content=f'Rule no {i}', created_at_ms=0, updated_at_ms=0,
                      project_path='/demo') for i in range(count)]
        self.bundle.write_text(json.dumps(dict(version=1, notes=notes)))

        def migrate(*args):
            start = time.monotonic()
            result = self.cli('import-viking', self.bundle, *args)
            print(args[0] if args else 'preview', count, round(time.monotonic() - start, 2), flush=True)
            return result

        tag = migrate()['etag']
        self.assertEqual(migrate('--apply', tag)['insert'], count)
        self.assertEqual(migrate('--apply', tag)['insert'], 0)
        self.assertEqual(migrate('--compare')['matched'], count)
        self.assertEqual(migrate('--publish', tag)['published'], count)
        self.assertEqual(migrate('--compare')['matched'], count)
        index = (self.home / 'memory' / 'MEMORY.md').read_bytes()
        self.assertLessEqual(len(index), 25000)
        self.assertLessEqual(len(index.splitlines()), 200)
        self.assertEqual(migrate('--rollback', tag)['removed'], count)
        self.assertEqual(migrate('--compare')['missing'], count)

    def test_invalid_index_does_not_write_any_bundle(self):
        make_pack(self.pack, corrupt=True)
        self.assertNotEqual(subprocess.run(self.convert, capture_output=True).returncode, 0)
        self.assertFalse(self.bundle.exists())


if __name__ == '__main__':
    unittest.main()
