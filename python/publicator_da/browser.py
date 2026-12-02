import logging
import shutil
import sqlite3
from pathlib import Path

log = logging.getLogger(__name__)
# The studio stays on its URL after Schedule (seen live 2026-11-04): the only success evidence is the
# deviation/update reply to that click. No reply, or one without status "success", reports unknown.
COMMIT_EVIDENCE_MS = 30000
COMMIT_URL = "https://www.deviantart.com/_napi/shared_api/deviation/update"
# The upload reply carries DeviantArt's refusal (e.g. "Unacceptable content", seen live 2026-12-02);
# without reading it, a refused upload only shows up as the form never appearing.
UPLOAD_REPLY_MS = 120000
UPLOAD_URL = "https://www.deviantart.com/_puppy/dashared/deviation/submit/upload/deviation"


def validate_profiles(data_root: Path, source: Path, work: Path) -> tuple[Path, Path]:
    data_root = Path(data_root).resolve()
    source, work = Path(source), Path(work)
    if not data_root.is_dir():
        raise ValueError("trusted data root must be a directory")
    if source.is_symlink() or work.is_symlink():
        raise ValueError("login and work profiles cannot be symlinks")
    source, work = source.resolve(), work.resolve()
    if source != data_root / ".deviantart-login" or work != data_root / ".deviantart-session":
        raise ValueError("profiles must be the designated children of the trusted data root")
    if source == work or source in work.parents or work in source.parents:
        raise ValueError("login and work profiles must be disjoint trees")
    return source, work


class BrowserSession:
    def __init__(self, open_command, data_root):
        self.command = open_command
        self.source, self.work = validate_profiles(
            data_root,
            Path(open_command["login_profile"]),
            Path(open_command["work_profile"]),
        )
        from playwright.sync_api import sync_playwright
        if not self.source.is_dir() or not any(self.source.iterdir()):
            raise RuntimeError("no valid DeviantArt session; run the real Firefox login first")
        if self.work.exists():
            shutil.rmtree(self.work)
        shutil.copytree(self.source, self.work, ignore=shutil.ignore_patterns(
            "cache2", "startupCache", "thumbnails", "*.log",
            "lock", ".parentlock", "parent.lock", "compatibility.ini",
        ))
        # Read the work copy before Firefox opens it: recent logins live only in the WAL, which an
        # immutable read of the source ignores, and reading the source normally would write beside it.
        cookies = self._cookies()
        self.playwright = None
        self.context = None
        try:
            self.playwright = sync_playwright().start()
            self.context = self.playwright.firefox.launch_persistent_context(
                str(self.work), headless=open_command["headless"], timezone_id=open_command["timezone"])
            self.page = self.context.pages[0] if self.context.pages else self.context.new_page()
            self.context.add_cookies(cookies)
            self.page.goto("https://www.deviantart.com/studio?new=1", wait_until="domcontentloaded", timeout=45000)
            self.page.wait_for_timeout(2000)
            if "/users/login" in self.page.url:
                raise RuntimeError("no valid DeviantArt session; sign in using the real Firefox login profile")
        except Exception:
            self.close()
            raise

    def _cookies(self):
        db = self.work / "cookies.sqlite"
        if not db.exists():
            return []
        con = sqlite3.connect(db)
        try:
            rows = con.execute("select name,value,host,path,isSecure,isHttpOnly from moz_cookies where host like '%deviantart%'").fetchall()
        finally:
            con.close()
        return [{"name": n, "value": v, "domain": h, "path": p or "/", "secure": bool(s), "httpOnly": bool(ho)} for n, v, h, p, s, ho in rows]

    def submit(self, job):
        state = {"commit_attempted": False}
        try:
            url = _submit_entry(self.page, job, lambda: state.__setitem__("commit_attempted", True))
            event = {"protocol": 1, "type": "scheduled", "attempt_id": job["attempt_id"], "uuid": job["uuid"]}
            if isinstance(url, str):
                event["url"] = url
        except Exception as exc:
            event = {"protocol": 1, "type": "unknown" if state["commit_attempted"] else "failed", "attempt_id": job["attempt_id"], "uuid": job["uuid"], "error": str(exc)}
        return event

    def close(self):
        context, self.context = getattr(self, "context", None), None
        playwright, self.playwright = getattr(self, "playwright", None), None
        try:
            if context:
                context.close()
        finally:
            if playwright:
                playwright.stop()


def set_checkbox(page, name, want=True):
    checked = lambda: page.evaluate('n => document.querySelector(`input[name="${n}"]`).checked', name) == want
    for _ in range(3):
        if checked():
            return
        page.evaluate('n => document.querySelector(`input[name="${n}"]`).click()', name)
        page.wait_for_timeout(300)
    if not checked():
        raise RuntimeError(f"checkbox {name} would not stay {want}")


def _tag_input(page):
    return page.locator('input[aria-errormessage$="-error"]').last


def _pick_schedule(page, s, before_save=lambda: None):
    # "Schedule Draft" dialog (seen live 2026-12-01): ids are React-generated, so anchor on roles, the
    # calendar's data-day cells (exact ISO date, no label parsing) and 15-minute "8:00 PM" time options.
    # Its Save already schedules the draft on DeviantArt, so it is the first outward commit.
    y, m, d, hour, minute = s["year"], s["month"], s["day"], s["hour"], s["minute"]
    caret = page.locator('button[aria-haspopup="menu"]').last
    caret.scroll_into_view_if_needed(); caret.click(); page.wait_for_timeout(800)
    page.locator('[role="menuitem"][label="Schedule"]').first.click(force=True)
    dialog = page.locator('[role="dialog"]:has(input[aria-label="Select time"])')
    trigger = dialog.locator('[role="button"][aria-haspopup="dialog"]')
    trigger.click(); page.wait_for_timeout(500)
    day = page.locator(f'td[role="gridcell"][data-day="{y}-{m:02}-{d:02}"] button')
    for _ in range(24):
        if day.count():
            break
        page.locator('button[aria-label="Go to the Next Month"]').click(); page.wait_for_timeout(200)
    else:
        raise RuntimeError(f"calendar did not expose the full requested date {y}-{m:02}-{d:02}")
    day.click(); page.wait_for_timeout(300)
    import calendar
    import re
    if (shown := trigger.inner_text().strip()) != f"{calendar.month_name[m]} {d}, {y}":
        raise RuntimeError(f"calendar shows {shown!r}, not {y}-{m:02}-{d:02}")
    time = f"{hour % 12 or 12}:{minute:02} {'AM' if hour < 12 else 'PM'}"
    page.get_by_label("Select time").click(); page.wait_for_timeout(300)
    page.locator('[role="option"]').filter(has_text=re.compile(rf"^\s*{re.escape(time)}\s*$")).click()
    page.wait_for_timeout(300)
    if (shown := page.get_by_label("Select time").input_value()) != time:
        raise RuntimeError(f"time picker shows {shown!r}, not {time!r}")
    before_save()
    dialog.locator("button", has_text=re.compile(r"^\s*Save\s*$")).click(); page.wait_for_timeout(1500)


def _pick_combo(page, combo, labels, what):
    # The combobox shows its selection as one comma-joined text (seen live 2026-11-18), so the only
    # exact state is its aria-controls listbox: one <label> per option wrapping a checkbox. A click
    # toggles an option: pick only unchecked labels, then check every one stuck.
    combo.scroll_into_view_if_needed()
    listbox_id = combo.get_attribute("aria-controls")
    if not listbox_id:
        raise RuntimeError(f"{what} dropdown is not linked to its combobox")
    listbox = page.locator(f'[role="listbox"][id="{listbox_id}"]')
    options = listbox.locator("label")

    def states():
        if combo.get_attribute("aria-expanded") != "true":
            combo.click(); page.wait_for_timeout(500)
        if listbox.count() != 1:
            raise RuntimeError(f"{what} dropdown is not unique")
        return options.evaluate_all(_OPTION_STATES)

    for label in labels:
        current = states()  # re-read per label: the live listbox may close or re-render after a click
        texts = [text for text, _ in current]
        if texts.count(label) != 1:
            raise RuntimeError(f"{what} option {label!r} is not offered exactly once")
        if not current[texts.index(label)][1]:
            options.nth(texts.index(label)).click(); page.wait_for_timeout(300)
    checked = {text for text, on in states() if on}
    combo.click(); page.wait_for_timeout(200)
    if missing := [label for label in labels if label not in checked]:
        raise RuntimeError(f"{what} did not stay selected: {missing}")


def _upload_reply(response):
    return response.request.method == "POST" and response.url.split("?")[0] == UPLOAD_URL


def _commit_reply(response):
    return response.request.method == "POST" and response.url.split("?")[0] == COMMIT_URL


# [exact label, checked] per option: aggregate combobox text would let a selected "Artwork" satisfy "Art".
_OPTION_STATES = r"""options => options.map(option => [
    option.textContent.replace(/\s+/g, " ").trim(),
    Boolean(option.querySelector('input[type="checkbox"]')?.checked),
])"""


def _clear_tags(page):
    chips = page.locator('[role="combobox"] span[role="button"][data-tag]')
    for _ in range(60):
        if not chips.count():
            return
        chips.first.click(); page.wait_for_timeout(80)
    if chips.count():
        raise RuntimeError("pre-filled tags would not clear")


def _submit_entry(page, job, before_commit):
    page.goto("https://www.deviantart.com", wait_until="domcontentloaded", timeout=45000)
    page.get_by_role("link", name="Submit").first.click(); page.wait_for_load_state("domcontentloaded", timeout=30000)
    with page.expect_file_chooser(timeout=15000) as fc:
        page.get_by_text("Upload Your Art", exact=True).click()
    with page.expect_response(_upload_reply, timeout=UPLOAD_REPLY_MS) as upload:
        fc.value.set_files(job["image_path"])
    if (body := upload.value.json()).get("status") != "success":
        raise RuntimeError(f"DeviantArt refused the upload: {body.get('errorDescription') or body}")
    page.locator('input[name="title"]').fill(job["title"])
    page.locator('[contenteditable="true"]').first.fill(job["description"])
    set_checkbox(page, "matureContent", True); set_checkbox(page, "isAiGenerated", True)
    tags = _tag_input(page); tags.click()
    _clear_tags(page)
    for tag in job["tags"]:
        tags.type(tag, delay=10); page.keyboard.press("Enter"); page.wait_for_timeout(120)
    if job.get("price") is not None:
        page.get_by_label("Sell as Premium Download").click(); page.wait_for_timeout(500)
        page.locator('input[name="downloadDollarPrice"]').fill(f'{float(job["price"]):g}')
    if job["tiers"]:
        combo = page.get_by_text("Submit to your subscribers").locator('xpath=following::*[@role="combobox"][1]')
        _pick_combo(page, combo, job["tiers"], "tiers")
    if job["galleries"]:
        combo = page.locator('xpath=//*[normalize-space(text())="Gallery"]/following::*[@role="combobox"][1]')
        _pick_combo(page, combo, job["galleries"], "galleries")
    _pick_schedule(page, job["schedule"], before_commit)
    set_checkbox(page, "matureContent", True)
    with page.expect_response(_commit_reply, timeout=COMMIT_EVIDENCE_MS) as reply:
        page.get_by_text("Schedule", exact=True).last.click()
    body = reply.value.json()
    if body.get("status") != "success":
        raise RuntimeError(f"DeviantArt did not confirm the schedule: {body}")
    return body.get("url")


def _noop_optional(page, job):
    return None


STEPS = [
    "Connect to www.deviantart.com", "Click on submit",
    'Click on "upload your art" and pick file `<pub.path>`',
    "Set as title <pub.title>", "Set as description <pub.description>",
    'Tick boxes "Mature" and "Created using AI tools"',
    'Drop all the pre-filled tags in the "Tags" field',
    'Copy the content of the tags file (<data-dir>/<"tags" path>, per the top-level "tags" key of publicator.toml) into the "Tags" field',
    'If the piece has a price, tick "Sell as Premium Download" and set the price',
    "Set the subscription tiers <pub.tiers>", "Add to galleries <pub.galleries>",
    "Schedule publication for the <pub.schedule>",
]


def check_steps(skill, steps):
    import re
    lines = Path(skill).read_text(encoding="utf-8").splitlines()
    in_steps, actual = False, []
    for line in lines:
        if line.strip().lower().startswith("### steps"):
            in_steps = True
            continue
        if in_steps and line.startswith("#"):
            break
        if in_steps and (m := re.match(r"\s*\d+\.\s+(.*\S)\s*$", line)):
            actual.append(m.group(1))
    norm = lambda value: re.sub(r"\s+", " ", value.replace("`", "")).strip()
    if [norm(s) for s in actual] == [norm(s) for s in steps]:
        print(f"check-steps OK: {len(steps)} steps in sync with the skill")
        return True
    print(f"check-steps DRIFT: skill has {len(actual)} steps, worker implements {len(steps)}", file=__import__("sys").stderr)
    return False
