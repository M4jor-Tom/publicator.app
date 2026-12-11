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

    Scenario: Switch between Pick and Calendar
      When the user returns to a tab
      Then Pick and Calendar each retain their own scroll position
      And Calendar's first opening in a session starts on today's week
      And native selection controls indicate focus and work from the keyboard

    Scenario: Scroll to unseen previews
      When pending placeholders come within one thumbnail of the viewport
      Then at most four previews load concurrently and more load as places free up
      And Calendar cards, Unscheduled strip cards included, follow the same rule with their own four

    Scenario: Inspect a loaded thumbnail
      When the user clicks a loaded Pick thumbnail or the Calendar panel preview
      Then the original fits a full-window black viewer, or the cached preview is used for mp4
      And the fitted image opens first, with no text visible
      And if the clicked publication has a description, including a current draft, one downward wheel step reveals its wrapped text and further scrolling can reach the end
      And the viewer also scrolls with Up, Down, Page Up, Page Down, Space, Shift+Space, Home and End without moving the underlying page
      And a thumbnail without a description stays image-only
      And click or Escape closes only the viewer, restoring the tab and scroll position; viewer scrolling and Calendar card shortcuts do not act on the page behind it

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
      Then its title, description and date are plain text in the Calendar panel, with no date controls or Delete…
      And any save of its title, description or date is refused as "locked after delivery"

    Scenario: Override the initial OpenRouter vision model
      When starting the UI with --openrouter-model NAME
      Then a supported model with or without the openrouter/ prefix is selected; an unsupported name fails at startup
