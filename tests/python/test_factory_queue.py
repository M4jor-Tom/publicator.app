import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
FACTORY = ROOT / 'factory'
URL = 'https://github.com/owner/repo/issues/'
CONCURRENCY = json.loads((FACTORY / 'config.json').read_text())['concurrency']

# Answers `issue list`, `issue view <n>` and the blocked_by API from answers.json;
# anything else, or a canned answer of null, exits 1.
GH_STUB = '''#!/usr/bin/env python3
import json, os, re, sys
answers = json.load(open(os.environ['GH_ANSWERS']))
args = sys.argv[1:]
if args[:2] == ['issue', 'list']:
    key = 'list'
elif args[:2] == ['issue', 'view']:
    key = 'view ' + args[2]
elif args[0] == 'api' and (m := re.fullmatch(
        r'repos/\\{owner\\}/\\{repo\\}/issues/(\\d+)/dependencies/blocked_by\\?per_page=100', args[1])):
    key = 'blocked_by ' + m[1]
else:
    key = None
if answers.get(key) is None:
    sys.exit(f'gh stub: unexpected {args}')
print(json.dumps(answers[key]))
'''


@pytest.fixture
def factory(tmp_path):
    factory = tmp_path / 'factory'
    (factory / 'bin').mkdir(parents=True)
    shutil.copy2(FACTORY / 'bin/job', factory / 'bin/job')
    shutil.copy2(FACTORY / 'config.json', factory / 'config.json')
    stubs = tmp_path / 'stubs'
    stubs.mkdir()
    (stubs / 'gh').write_text(GH_STUB)
    (stubs / 'gh').chmod(0o755)
    return factory


def issue(n):
    return {'number': n, 'title': f'Issue {n}', 'url': f'{URL}{n}'}


def blocker(n, state, url=URL):
    return {'number': n, 'state': state, 'html_url': f'{url}{n}'}


def job(factory, answers, *args):
    (factory.parent / 'answers.json').write_text(json.dumps(answers))
    env = {**os.environ, 'GH_ANSWERS': str(factory.parent / 'answers.json'),
           'PATH': f"{factory.parent / 'stubs'}{os.pathsep}{os.environ['PATH']}"}
    return subprocess.run([factory / 'bin/job', *args], cwd=factory.parent, env=env,
                          capture_output=True, text=True, timeout=10)


def queue_rows(factory, answers):
    result = job(factory, answers, 'queue')
    assert result.returncode == 0, result.stderr
    return {int(row[1]): row for row in (line.split('\t') for line in result.stdout.splitlines())}


def test_open_blockers_hold_the_issue(factory):
    rows = queue_rows(factory, {
        'list': [issue(28), issue(29)],
        'blocked_by 28': [blocker(27, 'open')],
        'blocked_by 29': [blocker(30, 'open'), blocker(26, 'closed'), blocker(27, 'open'),
                          blocker(5, 'open', 'https://github.com/other/lib/issues/')],
    })
    assert rows[28] == ['wait', '28', '-', '-', 'blocked by #27']
    assert rows[29] == ['wait', '29', '-', '-', 'blocked by other/lib#5, #27, #30']


def test_closed_or_no_blockers_is_new(factory):
    rows = queue_rows(factory, {
        'list': [issue(28), issue(29)],
        'blocked_by 28': [blocker(27, 'closed')],
        'blocked_by 29': [],
    })
    assert rows[28] == ['new', '28', '-', '-', 'Issue 28']
    assert rows[29] == ['new', '29', '-', '-', 'Issue 29']


def test_blocked_issue_takes_no_slot(factory):
    free = list(range(1, CONCURRENCY + 1))
    answers = {'list': [issue(n) for n in free + [99]], 'blocked_by 99': [blocker(98, 'open')]}
    answers.update({f'blocked_by {n}': [] for n in free})
    rows = queue_rows(factory, answers)
    assert [rows[n][0] for n in free] == ['new'] * CONCURRENCY
    assert rows[99][0] == 'wait'


def test_issue_with_a_job_skips_the_lookup(factory):
    folder = factory / 'jobs/001-issue-28'
    folder.mkdir(parents=True)
    (folder / 'job.json').write_text(json.dumps({
        'id': '001-issue-28', 'issue': 28, 'stage': 'needs-human', 'pr': None, 'round': 1}))
    rows = queue_rows(factory, {'list': [issue(28)]})
    assert rows[28] == ['wait', '28', '001-issue-28', 'needs-human', 'give feedback']


def test_create_refuses_a_blocked_issue(factory):
    result = job(factory, {
        'view 28': {**issue(28), 'state': 'OPEN', 'labels': [{'name': 'factory'}], 'body': '',
                    'author': {'login': 'someone'}, 'comments': []},
        'blocked_by 28': [blocker(27, 'open')],
    }, 'create', '28')
    assert result.returncode == 1
    assert 'blocked by #27' in result.stderr
    assert not (factory / 'jobs').exists()


def test_failed_lookup_fails_the_queue(factory):
    result = job(factory, {'list': [issue(28)]}, 'queue')
    assert result.returncode == 1
    assert result.stderr.startswith('job:')
