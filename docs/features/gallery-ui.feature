Feature: Review artwork in the native gallery

  Rule: Pick searches a runtime subset of configured publicable roots

    Scenario: Open Pick for the first time
      When the UI starts
      Then all configured publicable paths are selected and the candidate limit defaults to 25
      And the available limits are Empty/0, 25, 50, 75, or 100

    Scenario: Inspect and pick a candidate
      When the user opens Show on one candidate and then picks it
      Then Show and Hide affect only that card's archived text or non-authoritative prompt candidates
      And picking keeps Pick open; a digest filename and its delete-confirmation path wrap inside their containers

    Scenario: Switch tabs or jump to a publication
      When the user returns to a tab
      Then the tab retains its scroll position unless a Jump puts the revealed publication at the top
      And Calendar's first opening in a session starts on today's week
      And native selection controls indicate focus and work from the keyboard

    Scenario: Scroll to unseen previews
      When pending placeholders come within one thumbnail of the viewport
      Then at most four previews load concurrently and more load as places free up
      And Calendar cards, Unscheduled strip cards included, follow the same rule with their own four

    Scenario: Inspect a loaded thumbnail
      When the user clicks a loaded thumbnail in any workflow tab or the Calendar panel
      Then the original fits a full-window black viewer, or the cached preview is used for mp4
      And the fitted image opens first, with no text visible
      And if the clicked publication has a description, including a current draft, one downward wheel step reveals its wrapped text and further scrolling can reach the end
      And the viewer also scrolls with Up, Down, Page Up, Page Down, Space, Shift+Space, Home and End without moving the underlying page
      And a thumbnail without a description stays image-only
      And click or Escape closes only the viewer, restoring the tab and scroll position; viewer scrolling and Publish shortcuts do not act on the page behind it

  Rule: Editing and deletion use the same persistent operations as the CLI

    Scenario: Confirm deletion after scrolling
      When the user opens Delete on a Pick tile or in the Calendar panel
      Then the confirmation stays visible without moving the list or the board
      And confirming in Pick deletes the unpicked file; in the Calendar panel it removes only the entry, its unsaved draft and its unsaved date input, and the artwork returns to Pick
      And a delivered publication's panel has no Delete…, so a delivered one cannot be deleted

    Scenario: A draft changes while its save is in flight
      When the earlier save completes
      Then the newer revision saves next and lands last, with at most one save in flight for the draft
      And navigation and generation flush drafts; a failed save stays visible for retry
      And reload shows persisted text wherever no unsaved or in-flight field takes precedence

    Scenario: Refresh while a custom date is unsaved
      Given a Calendar panel has unsaved custom date input
      When the user refreshes
      Then workflow and history reload from disk, prompt labels resolve against a refreshed archive, and unsaved custom dates are discarded
      And saving a date, by profile, Save custom, Lock, Unlock or a drag, also clears that image's custom input

    Scenario: An old response arrives after a reload or publish run
      When a stale reload, calendar, thumbnail or publish reply arrives
      Then it cannot change the current rows or an already finished or different publish run

  Rule: Title, description and date are edited freely until the first delivery

    Scenario: Edit in the Calendar panel
      Given a publication without a published_or_scheduled apparition
      When the user saves its date, title or description in its Calendar panel, in any order
      Then each save persists on its own and nothing is sent
      And its Calendar panel shows editable Title and Description with Generate and Save draft, then Profile, the custom date and time with Save custom, Lock and Delete…

    Scenario: A delivered publication is read-only
      Given a publication with a published_or_scheduled apparition
      When the user views it
      Then it is listed only in Publish, where its title and date are plain text, and its Calendar panel has no date controls or Delete…
      And any save of its title, description or date is refused as "locked after delivery"

    Scenario: Jump from Calendar to a publication
      Given a publication, delivered or not, dated or not, with or without a title and description
      When the user jumps to it from Calendar
      Then Publish opens with it revealed at the top

    Scenario: Jump from Calendar to a publication before every platform's start date
      Given a publication that would open in Publish but is dated before both the DeviantArt and SubscribeStar inclusion_start_date
      When the user jumps to it from Calendar
      Then Calendar stays open and a one-line message says it is before every platform's start date

  Rule: Publish selection is not submission

    Scenario: Choose platforms before editing is finished or after delivery
      When the user views Publish
      Then the list and tab count include, once, every picked artwork that DeviantArt or SubscribeStar is owed, even after delivery or before its title, description or date is set
      And DeviantArt and SubscribeStar (selection only) have independent checkboxes operable by keyboard
      And a selection saves across Refresh without submitting anything

    Scenario: See each platform's delivery status
      When the user views a Publish row
      Then one line under its date lists each platform it has an apparition for, DA first, then SubscribeStar, then others as stored
      And an unsent apparition of a platform that is not owed the publication is left out
      And each reads "<platform>: <status>" with status sent, ready, incomplete, failed or unknown, joined by " · "
      And a pending DeviantArt target reads "incomplete" until Publish selected would send it
      And a row with no apparitions reads "No platform selected"

    Scenario: Select or clear an entire platform column
      When the user changes the header checkbox
      Then it reflects none, some, or all editable cells selected and changes only those cells in that column
      And a header with no editable cells is disabled
      And a successful cell stays checked and locked; both cells of an unresolved attempt stay locked
      And a cell the platform is not owed is ignored: it does not count toward none, some or all, and tick-all and clear-all leave it unchanged

    Scenario: Both platforms start on 1 December
      Given [deviantart] and [subscribestar] set inclusion_start_date = 2026-12-01T00:00:00 with [schedule].timezone Europe/Paris
      When the user views Publish
      Then an artwork sent to DeviantArt on 24 November is not listed and not counted in the tab label
      And Calendar still shows it
      And an artwork planned for 8 December is listed with both checkboxes

    Scenario: Only SubscribeStar starts on 1 December
      Given only [subscribestar] sets inclusion_start_date = 2026-12-01T00:00:00 with [schedule].timezone Europe/Paris
      When the user views Publish
      Then the artwork sent to DeviantArt on 24 November is still listed, because DeviantArt counts everything
      And its DeviantArt cell reads "Published (locked)", its status line reads "DA: sent" and it has no SubscribeStar checkbox

    Scenario: A cell before its platform's start date
      Given a listed publication dated before SubscribeStar's start date that already has an unsent SubscribeStar entry
      When the user views Publish
      Then its SubscribeStar cell has no checkbox and keyboard cell navigation skips it
      And its status line has no SubscribeStar entry, and reads "No platform selected" when no entry is left
      And the entry stays unchanged in publications.json and an explicit tick or untick of it is refused
      And a published_or_scheduled entry still shows as sent and locked, whatever the start date

    Scenario: Explicitly publish eligible DeviantArt selections
      When the user presses Publish selected
      Then only sendable pending DeviantArt selections are sent: complete title and description and a saved date
      And SubscribeStar remains selection-only
      And each other checked pending DeviantArt image gets a line "<file> — skipped: <reasons>" under the button, in store order
      And the reasons are "no publication date", "no title", "no description" and "title over 50 characters", joined by ", "
      And the lines stay until the next press or a Refresh that reloads
      And the button is enabled whenever a checked pending DeviantArt target exists; a press with nothing ready shows only the skip lines and starts no run
      And publishing is unavailable with no checked pending DeviantArt target or while an unresolved attempt requires reconciliation

    Scenario: A checked DeviantArt entry before DeviantArt's start date
      Given the only checked pending DeviantArt entry is dated before the DeviantArt inclusion_start_date
      When the user views Publish or presses Publish selected
      Then Publish selected is disabled with "No pending registered deliveries selected"
      And no skip line is shown and nothing is sent

    Scenario: Edit DeviantArt options
      Given a row with a pending DeviantArt apparition
      When the user views Publish
      Then its price, tiers and galleries are editable
      And they are locked while another operation or a publish run is active, or an unresolved attempt locks the row

    Scenario: Close, refresh or submit again during publishing
      When a close is requested, including after draft discard, save or status refresh
      Then the UI offers Wait or Cancel and does not exit before the durable result and worker cleanup
      And Refresh and a second publish are refused while the run is active

    Scenario: Override the initial OpenRouter vision model
      When starting the UI with --openrouter-model NAME
      Then a supported model with or without the openrouter/ prefix is selected; an unsupported name fails at startup
