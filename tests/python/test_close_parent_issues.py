import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / '.github/workflows/close-parent-issues.yml'
API = 'https://api.github.com'
REPO = 'owner/repo'

# Serves {number: {"state", "parent"}} from issues.json, applies --jq with jq,
# and records `gh issue close` in closes.json while marking the issue closed.
FAKE_GH = '''
import json, subprocess, sys
from pathlib import Path
issues = json.loads(Path('issues.json').read_text())
args = sys.argv[1:]
if args[:2] == ['issue', 'close']:
    closes = json.loads(Path('closes.json').read_text())
    closes.append(args[2:])
    Path('closes.json').write_text(json.dumps(closes))
    issues[args[2]]['state'] = 'closed'
    Path('issues.json').write_text(json.dumps(issues))
    sys.exit(0)
assert args[0] == 'api', args
args = [a for a in args[1:] if a != '--paginate']
path, jq = args[0], args[args.index('--jq') + 1]
parts = path.split('/')[4:]  # repos/OWNER/REPO/issues/N[/sub_issues]
number = parts[0]
if number not in issues:
    sys.exit('gh: Not Found (HTTP 404)')
if parts[1:] == ['sub_issues']:
    body = [{'number': int(n), 'state': i['state']} for n, i in issues.items() if i.get('parent') == int(number)]
else:
    parent = issues[number].get('parent')
    url = parent if isinstance(parent, str) else parent and '%s/repos/%s/issues/%d' % (API, REPO, parent)
    body = {'number': int(number), 'state': issues[number]['state'], 'parent_issue_url': url}
sys.stdout.write(subprocess.run(['jq', '-r', jq], input=json.dumps(body), capture_output=True,
                                text=True, check=True).stdout)
'''


def run_script():
    lines = WORKFLOW.read_text().splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == 'run: |') + 1
    indent = len(lines[start]) - len(lines[start].lstrip())
    body = []
    for line in lines[start:]:
        if line.strip() and len(line) - len(line.lstrip()) < indent:
            break
        body.append(line)
    return textwrap.dedent('\n'.join(body)) + '\n'


def close(tmp_path, issues, closed):
    bin_dir = tmp_path / 'bin'
    bin_dir.mkdir()
    gh = bin_dir / 'gh'
    gh.write_text(f'#!{sys.executable}\nAPI, REPO = {API!r}, {REPO!r}\n{FAKE_GH}')
    gh.chmod(0o755)
    (tmp_path / 'issues.json').write_text(json.dumps({str(n): i for n, i in issues.items()}))
    (tmp_path / 'closes.json').write_text('[]')
    env = {'PATH': f"{bin_dir}:{os.environ['PATH']}",
           'GITHUB_API_URL': API, 'GH_REPO': REPO, 'GH_TOKEN': 'fake', 'ISSUE': str(closed)}
    result = subprocess.run(['bash', '-c', run_script()], cwd=tmp_path, env=env,
                            capture_output=True, text=True, timeout=10)
    return result, json.loads((tmp_path / 'closes.json').read_text())


def closed_by(child, parent):
    return [str(parent), '--reason', 'completed', '--comment',
            f'All sub-issues are closed; the last was #{child}.']


def test_last_sub_issue_closes_parent(tmp_path):
    issues = {1: {'state': 'open'}, 2: {'state': 'closed', 'parent': 1}, 3: {'state': 'closed', 'parent': 1}}
    result, closes = close(tmp_path, issues, 3)
    assert result.returncode == 0, result.stderr
    assert closes == [closed_by(3, 1)]


def test_open_sibling_keeps_parent_open(tmp_path):
    issues = {1: {'state': 'open'}, 2: {'state': 'open', 'parent': 1}, 3: {'state': 'closed', 'parent': 1}}
    result, closes = close(tmp_path, issues, 3)
    assert (result.returncode, closes) == (0, []), result.stderr


def test_issue_without_parent_closes_nothing(tmp_path):
    result, closes = close(tmp_path, {5: {'state': 'closed'}}, 5)
    assert (result.returncode, closes) == (0, []), result.stderr


def test_chain_closes_parent_then_grandparent(tmp_path):
    issues = {1: {'state': 'open'}, 2: {'state': 'open', 'parent': 1}, 3: {'state': 'closed', 'parent': 2},
              4: {'state': 'closed', 'parent': 1}}
    result, closes = close(tmp_path, issues, 3)
    assert result.returncode == 0, result.stderr
    assert closes == [closed_by(3, 2), closed_by(2, 1)]


def test_closed_parent_is_left_alone(tmp_path):
    issues = {1: {'state': 'closed'}, 2: {'state': 'closed', 'parent': 1}}
    result, closes = close(tmp_path, issues, 2)
    assert (result.returncode, closes) == (0, []), result.stderr


def test_parent_in_another_repository_is_skipped(tmp_path):
    issues = {2: {'state': 'closed', 'parent': f'{API}/repos/other/repo/issues/1'}}
    result, closes = close(tmp_path, issues, 2)
    assert (result.returncode, closes) == (0, []), result.stderr


def test_failing_gh_call_fails_the_run(tmp_path):
    result, closes = close(tmp_path, {2: {'state': 'closed', 'parent': 1}}, 2)
    assert result.returncode != 0 and closes == []
    assert 'Not Found' in result.stderr


def test_run_script_has_no_expression():
    script = run_script()
    assert 'gh issue close' in script and '${{' not in script
