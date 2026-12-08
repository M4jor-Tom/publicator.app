# Roadmap

Open work only; remove an item when it lands. The completed Rust/Iced migration plan, its checkpoints and the fab0d03 review live in Git history (`7b10352` is the last full migration roadmap).

## DeviantArt worker and images

- The manual fallback (`echo-first` → SKILL upload) hands over the original file, which can be `.webp`; DeviantArt refuses `.webp`, while automation converts via `images::prepare_upload`.
- The worker's `_pick_combo` (`python/publicator_da/browser.py`) only ensures the requested tiers and galleries are selected: it never deselects ones DeviantArt pre-selects that the job did not request, and leaves the tier box untouched when the job has no tiers, so a piece approved free could go out subscriber-only if DeviantArt pre-fills tiers. The new tier check is also unproven on the live page: selected chips must show the exact option text, otherwise every tiered publish fails safely before commit. Needs live-page knowledge: verify on the next supervised tiered publish, then make the selection exact.

## SubscribeStar publishing (issue #3)

`[subscribestar]` in `publicator.toml` is parsed and validated (`src/config.rs`); nothing reads it yet. Remaining slices:

- Browser profile: read `[browser].binary`/`profile` from `publicator.local.toml`, resolve the Firefox profile from `profiles.ini`, detect a locked profile, and publish from a private copy.
- Browser flow: the SubscribeStar worker (driver, Nix packages, account timezone, offline DOM fixture, publishing skill) and a `docs/features/subscribestar-publish.feature`.
- Publishing: generalize `publishing.rs`, `publish_journal.rs`, `publish_protocol.rs`, receipts and the worker beyond DeviantArt; require every `[schedule]` profile in `profile_tiers` at send time; use `[subscribestar].tags`/`tiers`.
- Surfaces: a CLI `--platform` (or app) and Publish-tab actions for SubscribeStar.
- Data: SubscribeStar apparitions in `publications.json`/`assets/publicationsSchema.json` (tiers are still DeviantArt-only).

## Native UI

- Calendar drag, left out of #42's first slice: after a drop, glide each card whose date changed from its old place to its new one in about 300 ms (to or from the list's edge for a week out of view), with `Animation` and `window::frames`.
- Calendar drag, left out of #42's first slice: scroll the list while a dragged card nears its top or bottom edge, so other weeks can be reached mid-drag.
- Calendar, left out of #42's first slice: a lock toggle on each card, reachable from the keyboard, calling `DateEdit::Lock`/`Unlock` (#51).
- Calendar, left out of #43's scheduling slice: describe in the side panel with today's draft rules and Generate, move the AI toolbar (source and model pickers, local-install consent, Generate missing, the batch summary) there, show the generation state on the description badge, remove the Describe tab, and make Open publication open only Publish.

- Iced 0.14's tiny-skia renderer damages a vertically centred text, such as a pick list's label, only from its centre down, so after switching cards the Calendar panel's Profile can keep the top half of the previous card's label until that area is redrawn (hover, resize or reload). Fix it upstream, or redraw the panel when the selection changes.

- Describe/Publish row previews (`row_previews` in `src/ui/mod.rs`) are neither cleared nor generation-stamped on reload, unlike Calendar's: a preview error, or the thumbnail of a row whose recorded file changed outside the app, stays until restart. Clear them where a load lands and drop stale `RowPreviewFinished` replies through `stale_load`.

## Testing

- The offline browser DOM tests (`tests/python/test_browser_dom.py`) skip silently when the host's `LD_LIBRARY_PATH` leaks into `nix develop` through the shellHook and Firefox fails to start, so `nix develop -c quality` can pass without them; fail or clear the variable instead.
- The native replay's `previews()` probe (`scripts/native-ui-replay.py`) can accept a frame where a visible card still shows "Loading preview…"; `calendar_panel_custom_profile_refresh_and_persistence` (then `schedule_custom_preset_refresh_and_persistence`) failed once on that race and passed 3/3 in isolation.
- Watch: one historical `publish_options_ui_persists_plural_allow_lists_zero_and_clear` failure was never explained; no current defect was found. Investigate if it recurs.

## Data directory (owner actions, outside this repo)

- Delete `.thumbs/` once: full-size entries written before the thumbnail fix are never evicted.
- Add `.publicator/` to the data repository's ignore rules before the first publishing receipt lands there.

## Backlog

- **Platform-independent scheduling.** Trigger `nix run .#da-publish -- --all --headless` from an external scheduler (e.g. a GitHub Actions cron) instead of paying for DeviantArt's premium scheduling. Not started; the runner needs the human-made PerimeterX login profile. Does not authorize live scheduling.
