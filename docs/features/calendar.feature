Feature: Schedule and publish artwork from Calendar

  Scenario: One card per dated publication
    Given dated publications, one with two saved apparitions and one with none
    When Calendar loads the store
    Then each shows as one card on its day in the configured schedule timezone, in stable date order
    And a card shows its time, its thumbnail without any click and its badges, but no title
    And a card whose artwork cannot be resolved shows Artwork unavailable where its thumbnail would be

  Scenario: List undated publications in the Unscheduled strip
    Given a publication with nothing sent and no planned date, with or without platforms, that has only its pick-time submission timestamp
    And another publication with neither a date override nor a submission timestamp
    When Calendar loads the store
    Then neither adds a card to a day, not even on its pick day
    And both show, in stored order, in an Unscheduled strip above the months that stays in view while they scroll
    And a strip card shows its thumbnail and badges but no time, opens the panel like any card, and is never dimmed
    And the strip scrolls sideways when its cards do not fit, and is absent when every publication is dated

  Scenario: Show each upcoming slot with its places
    Given schedule profiles, or the default profile when none is configured
    When Calendar shows a day holding an upcoming slot of a profile
    Then the slot shows a header with its local time and profile name, like 20:00 tuesday, wrapping inside its day
    And then as many places as the profile's per_slot: its cards first, then dashed free placeholders reading free
    And a slot's cards are those dated at exactly its instant, and show no time of their own
    And a free placeholder is never pressed, outlined or visited by Tab

  Scenario: Order a slot's cards like the scheduler
    Given a slot holding a queue member stored before a locked publication
    When Calendar shows the slot
    Then the locked publication takes the first place
    And as the scheduler packs places, locked, delivered, held or unknown-profile publications come first, then the queue, each in stored order

  Scenario: Show every card of an over-capacity slot
    Given a slot of two places holding three locked publications
    When Calendar shows the slot
    Then it shows all three cards and no free placeholder

  Scenario: Keep a custom-dated card beside a slot
    Given a locked publication at 15:30 on a day with a 20:00 slot
    When Calendar shows the day
    Then its card shows its own time outside the slot's places, before the slot in time order

  Scenario: Show past days without slots
    Given a past day, and a slot of today whose time has passed
    When Calendar shows them
    Then their cards show their own times, with no slot header or free placeholder

  Scenario: Reach a free slot after the last publication
    When Calendar lists its months
    Then they run from the earliest publication's month through the month after the later of the last publication's and the current month
    And with no dated publication they are the current and the next month

  Scenario: Read a card's badges without colour
    Given a dated publication
    When Calendar shows its card
    Then a D badge is complete (+, green) when the saved title and description pass the metadata check, else missing (-, red)
    And while a generation run has covered the image since the last Refresh, that badge shows its state instead: queued (AI., grey), generating (AI~, accent), done (AI+, green) or failed (AIx, red)
    And each platform with an entry shows its delivery status: sent (+, green), ready (*, accent), incomplete (!, amber), failed (x, red) or unknown (?, red)
    And DeviantArt and SubscribeStar without an entry show off (o, grey) when owed, and nothing when not owed
    And an unsent entry of a platform that is not owed shows nothing, while a sent entry always shows sent
    And badges read DA, SS, PX for pixiv, else the platform's first two letters, with DeviantArt first, SubscribeStar next and others in record order
    And a lock badge shows while the date is kept by hand or something was sent

  Scenario: Frame a card by its deliveries
    Given cards with nothing sent, something sent, and everything sent in the past
    When Calendar shows them
    Then nothing sent has a dashed frame regardless of date
    And something sent has a solid frame
    And a past card with every delivery sent is dimmed without a frame

  Scenario: Frame the selected card
    When the user opens a card's panel from the board or the Unscheduled strip
    Then the card has a solid 3-pixel white (#f0f0f0) frame instead of its delivery frame
    And the frame follows the panel when it switches cards, and goes away when it closes
    And a store reload keeps the panel and frame on the same publication while it still exists
    And drag target, hovered target and refused outlines win over keyboard focus, which wins over selection, then moved, then ordinary delivery styling
    And a plain drag look does not override the frame, and the moved caption and delivery badges stay visible

  Scenario: Fit the board to the window
    When Calendar shows the board
    Then it spans the window width, or the width left of an open panel when there is room for readable day columns
    And when there is not enough room beside the panel, the panel stacks below the board and both scroll independently
    And a day pairs its cards when each thumbnail can be at least 88 pixels wide, or 64 beside the panel, and otherwise stacks them
    And a slot's places pair or stack by the same rule, a third place starting a new row and a lone last place keeping its half
    And an Unscheduled strip card keeps a fixed width with a thumbnail at least 88 pixels wide
    And a crowded day grows its whole week, blank cells included, to the tallest day's height

  Scenario: Inspect a publication in the panel
    When the user clicks a card, thumbnail included
    Then a panel opens beside the board, or below it in a narrow window, with the large preview, file name, title, description, date and one status line per badged platform
    And with nothing sent the title and description are fields, with Generate and Save draft, above the date
    And a sent platform whose stored URL is a valid HTTP(S) URL offers Open actual URL for exactly that URL
    And the prompt match is shown, never as exact unless it is
    And clicking the panel's preview opens the full-window viewer, whose Escape closes only the viewer
    And Escape or Close then closes the panel
    And the panel scrolls when its content is taller than the window, and nothing in it widens it

  Scenario: Schedule from the panel
    Given the panel of a publication with nothing sent, on the board or in the Unscheduled strip
    Then under its date it shows Profile, the date and time with Save custom, and Lock, ticked while the date is kept by hand
    When the user chooses a profile, even its current one
    Then the publication goes unlocked to the end of that profile's queue, and the status line says "Tiers and price now follow <profile>" when that reset its DeviantArt options
    When the user types a date and time and presses Save custom
    Then the publication is locked at that exact wall time in the schedule timezone, past dates included, and Save custom with nothing typed writes nothing
    When the user ticks Lock, or clears it
    Then the publication keeps its date and is locked, or returns to its profile's queue, and the card's lock badge follows
    And every save reloads the board, which clears the moved outlines and adds none

  Scenario: Refuse a date save from the panel
    Given the panel of a publication with nothing sent
    When a save, a generation or a publish run is under way and the user chooses a profile, presses Save custom or changes Lock
    Then nothing is written and the status line says "Wait for the current save to finish before moving a card", "Wait for generation to finish before moving a card" or "Publishing is active; move cards after it finishes"
    When the save itself is refused, like Lock on a publication without a planned date
    Then the store is unchanged, Profile and Lock show the stored state, and the status line reads "Could not save the date: <reason>"
    And any entered date and time stay available for retry until a panel date save succeeds

  Scenario: Delete a publication from the panel
    Given the panel of a publication with nothing sent
    When the user presses Delete…, the panel's last control
    Then a confirmation floats over the Calendar however far the board is scrolled
    And Cancel writes nothing, and on an image whose generation is queued or running Delete… says "Wait for this image's generation to finish"
    And the confirmation warns that unsaved edits will be discarded
    And successful confirmed deletion removes only that entry and its unsaved metadata, date and publishing options: the artwork returns to Pick and the panel closes
    And no save of the discarded draft follows

  Scenario: The panel of a sent publication
    Given a publication with something sent
    When the user opens its panel
    Then its title, description and date are plain text, with no Title or Description field, Generate, Save draft, Profile, date, Save custom, Lock or Delete…

  Scenario: Edit the title and description in the panel
    Given the panel of a publication with nothing sent
    Then under the file name it shows Title, a one-line field, and Description, a field of several lines at most 120 pixels tall, each with the draft's text when there is one, else the stored text
    And Generate with its state line, then Save draft with the line "Title: saved; description: unsaved"
    And both fields fill the panel's width without widening it, and the preview still opens the viewer
    When the user types in either field
    Then the draft rules apply: a pause in typing saves, at most one save is in flight per draft, the newer revision lands last, changing tab, closing the window and generating save drafts first
    And Enter in Title or Save draft saves at once
    And a failed save keeps the text and says so on the status line, and Retry save lands it
    And selecting another card or closing the panel saves the draft first; a failed save keeps the panel and draft open

  Scenario: A landed save updates the board in place
    Given the panel's title or description was saved
    When the save lands
    Then the card's badges and the toolbar's Generate missing (N) follow without a reload
    And the description field keeps its text and cursor, the thumbnails do not reload and the moved outlines stay
    And a failed save changes no card

  Scenario: Generate from the panel
    Given the panel of a publication with nothing sent
    When the user presses Generate
    Then unsaved text is saved first, then the image is generated with the toolbar's provider and model
    And the state line beside Generate reads Queued, Generating…, Generated, or Failed with the error, and is empty when no generation has covered the image since the last Refresh
    And a generation that finishes reloads the board, which clears the moved outlines
    And other images' states and the last batch summary stay until replaced or Refresh

  Scenario: Refuse to describe a busy image
    Given an image whose generation is queued or running
    When the user edits its title or description, presses Save draft, Generate or Delete… in its panel
    Then nothing is written and the status line says "Wait for this image's generation to finish"
    When the user presses Generate missing (N) while a batch runs
    Then nothing starts and the status line says "A batch generation is already running"

  Scenario: Choose the AI provider and model in the toolbar
    When Calendar shows the board
    Then a toolbar above the Unscheduled strip and the months, left of an open panel, stays in view while the months scroll
    And it shows the AI provider choices, OpenRouter and Local Ollama, and the model choices, the current ones pressed
    And the initial model is the one --openrouter-model selects
    And with Local Ollama chosen it shows "Checking local model fit…", then the fit and whether the model is installed
    And it wraps without clipping in a narrow window or beside the open panel, and its lines never reset the months' scroll

  Scenario: Confirm a local install from the toolbar
    Given Local Ollama and a model that fits but is not installed
    When the user presses Generate in the panel or Generate missing (N)
    Then the toolbar shows "Install <model> and generate?" with Confirm install and generate and Cancel, in view however far the board is scrolled
    And a change of provider or model while it waits is ignored
    And Cancel neither installs nor generates, and Confirm install and generate installs that model, then generates

  Scenario: Generate missing descriptions from the toolbar
    Given N publications with nothing sent and a blank title or description
    Then the toolbar shows Generate missing (N)
    When the user presses it
    Then those publications are generated one after another, and with N at 0 nothing starts
    And the batch summary line under the choices reads "Preparing N…", "Generating K of N · D done · F failed", "Generated S of N" with failures counted, or "Generation failed" with the error, until Refresh
    And each card's description badge follows its image through queued, generating, done or failed

  Scenario: OpenRouter asks Generate missing (N) to wait
    Given Generate missing (N) runs one publication at a time with OpenRouter
    When an OpenRouter request waits and retries after a rate limit
    Then only the current image's badge shows generating and the others stay queued
    And pressing Generate missing (N) again starts nothing
    And the summary counts one outcome per publication, not one per attempt

  Scenario: Type in the panel's fields
    Given a panel field (including price or reconciliation URL) has the focus
    When the user types, including Backspace, the arrows, Space, Escape, Tab and Enter
    Then no card opens, locks, moves or unschedules; Tab and Shift+Tab traverse focusable controls normally
    And Escape only leaves the field; a second Escape closes the panel

  Scenario: Keep the panel through a refresh
    Given the panel is open
    When the user refreshes
    Then the panel stays open while a publication with that uuid still exists, and closes otherwise

  Scenario: Use the board from the keyboard
    When the user presses Tab or Shift+Tab on the Calendar
    Then an accent outline moves through the Unscheduled strip’s cards, then the board’s in on-screen order, then through focusable controls
    And the board's order is days by date, a day's items by time and a slot's cards in place order, never a free placeholder
    And Enter or Space opens the outlined card's panel, unless a panel field has the focus
    And L, in either case and without Ctrl, Alt or Super, flips the outlined card's lock like its lock toggle
    And L typed in a panel field, with no outlined card, with the viewer open or on another tab changes nothing
    And U, in either case and without Ctrl, Alt or Super, unschedules the outlined card like its panel's Unschedule, with or without the panel open
    And U typed in a panel field, with no outlined card, with the viewer open, on another tab or on an unscheduled card changes nothing

  Scenario: Lock or unlock a card from its lock toggle
    Given a card on the board or in the Unscheduled strip with nothing sent
    Then its badge row ends with a lock toggle that reads "lock", like the lock badge, while the date is kept by hand and "unlocked" otherwise
    And a card with something sent shows the plain lock badge and no toggle
    When the user clicks the toggle
    Then the publication keeps its date and is locked, or returns to its profile's queue, as the panel's Lock does
    And the click neither selects the card nor changes the panel, and a press on the toggle never starts a drag
    And the reload shows the same state on the toggle and on the panel's Lock, and marks no card as moved
    And the toggle adds no Tab stop and never widens its card

  Scenario: Refuse a lock change from a card
    When the user clicks a card's lock toggle, or presses L on the outlined card, and the change is refused
    Then nothing is written and the status line says why in the panel's words: a save or publish run under way, or "Could not save the date: <reason>" for a held card or a lock without a planned date
    And L on a card with something sent says "<name> cannot be unlocked: something was sent for it"
    And unlocking a locked undated card returns it to its profile's queue, while a card without a profile only loses its lock

  Scenario: Drag a card to move it
    Given a card on the board or in the Unscheduled strip with nothing sent and no send in flight or unresolved holding it
    When the user presses it with the left button and moves the pointer more than about 4 pixels
    Then a copy of the card follows the pointer
    And every place, free place and day the card can drop on is highlighted, the one under the pointer more brightly
    And for a card from the board the Unscheduled strip is highlighted too, heading included
    And days before today and cards that are locked, sent or held show as not allowed, and so does the pointer over them
    And the rest of the board, the selection and the panel stay as they are

  Scenario: A click still selects
    When the user presses and releases a card moving the pointer less than the drag threshold
    Then the card is selected and its panel opens, whether or not it can be dragged
    And a free place still does nothing

  Scenario: Refuse to drag a sent or held card
    Given a card with something sent for it, or held by a send in flight or unresolved
    When the user moves it past the drag threshold
    Then no drag starts and the status line says why, like "Sea cannot move: something was sent for it"

  Scenario: Refuse to drag while saving, generating or publishing
    Given a save, a generation (one image or a batch) or a publish run is under way
    When the user moves a card past the drag threshold
    Then no drag starts and the status line says "Wait for the current save to finish before moving a card", "Wait for generation to finish before moving a card" or "Publishing is active; move cards after it finishes"
    And when one starts during a drag, the drop is cancelled with the same message

  Scenario: Cancel a drag
    Given a card is being dragged
    When the user presses Escape, or releases it anywhere that accepts no drop
    Then the drag ends without writing anything or marking any card
    And Escape closes neither the panel nor the viewer

  Scenario: Scroll the list while dragging a card near its edge
    Given a card from the board or the Unscheduled strip is being dragged
    When the pointer is held within 40 pixels of the list's top or bottom edge, moving or not
    Then the list scrolls that way at a steady 600 pixels a second
    And the card's copy stays at the pointer, the spot under the pointer is the one highlighted, and a release drops there
    And thumbnails of the weeks that scroll into view load as after a wheel scroll
    And the scrolling stops when the pointer leaves the band, moves off the list or out of the window, at the list's first or last week, and when the drag ends
    And it writes nothing: after a cancelled drag the list stays where it scrolled to, also when the tab reopens

  Scenario: Drop on a slot's card or free place
    Given an upcoming slot
    When a card is dropped on the slot's card at place i, or on its k-th free place
    Then the move operation moves it to that slot's place i, or to place n + k where n is the slot's card count, counting places from 0
    And a locked, sent or held card accepts no drop
    And a drop on another profile's slot changes the card's profile

  Scenario: Drop beyond the end of the queue
    When a queue card is dropped on a free slot after the last card of its queue
    Then the move operation locks it on that slot and its card shows the lock badge

  Scenario: Drop on a day without a slot
    Given a day from today on that holds no upcoming slot of any profile, with or without cards
    When a card is dropped on it
    Then the move operation gives the card a locked custom date on that day at its current time of day
    And on a day that holds an upcoming slot only that slot's places and cards accept a drop
    And a day before today never accepts one, and the Unscheduled strip accepts only a card from the board

  Scenario: Drop where the card already is
    When a card is dropped on its own place, a free place of its own slot or the day it is already on
    Then nothing is written

  Scenario: Report a refused move
    When the move operation refuses a drop, like a day whose time of day has already passed
    Then publications.json is unchanged, nothing glides, no card is marked and the status line reads "Could not move <name>: <reason>"

  Scenario: Show what a move changed
    When a move succeeds and the store reloads
    Then every card whose date changed, or that left or joined the Unscheduled strip, glides to its new place
    And when the glide ends it has a moved outline and a caption naming where it was, like "from Tue 8" or "from Unscheduled"
    And the caption wraps inside its card, breaking a word that is wider than the card rather than clipping it
    And the keyboard focus outline wins over the moved outline while a card is focused
    And the status line appears when the store reloads, without waiting for the glide, and reads "<name> moved to <Ddd D Mon>; <n> others rescheduled", saying "1 other" for one and nothing for none, where the name is the title, or the file name while the title is empty
    And when the move reset unsent DeviantArt tiers, galleries and price it adds ". Tiers and price now follow <profile>"

  Scenario: Rescheduled cards glide to their new place
    Given a move succeeded and the store has reloaded with it written
    When the board shows the new dates
    Then each card whose date changed, or that left or joined the Unscheduled strip, the dropped one included, glides for 300 ms, easing in and out, from where it was drawn at the drop to where the board now lays it out
    And a card whose date is unchanged, like one pushed to the next place of its own slot, neither glides nor is marked: it redraws at its new place at once
    And its new place is followed as thumbnails load and weeks change height during the glide
    And a card going to or coming from a week above or below the view glides to or from the list's nearer edge, flush inside it, while a strip end stays where it is
    And a card whose old and new places are both out of the view does not glide, and neither does one whose place could not be measured: it shows at its new place
    And the gliding copy is the card's thumbnail as loaded at the drop, or its name, in the dragged copy's frame, sized like the card, and the card itself is not drawn at its new place until the glide ends
    And clicks, the wheel, keys and a new drag reach the board during the glide
    And the glide writes nothing: publications.json is the same at its start and its end
    And only a drop glides: a panel date save, Unschedule, U, a lock toggle, L, a delete and a Refresh redraw at once

  Scenario: Drop a card on the Unscheduled strip
    Given a card from the board with nothing sent and no send holding it, locked or not
    When it is dropped anywhere on the Unscheduled strip, its heading and cards included
    Then the unschedule operation removes its date, lock and profile, and it shows in the strip
    And the unlocked cards behind it in its profile's queue move up, and locked ones keep their dates
    And its title, description, platforms and DeviantArt tiers, price and galleries are unchanged

  Scenario: Drop on an empty drop zone
    Given no publication is in the Unscheduled strip
    When the user drags any card
    Then an empty drop zone headed "Unscheduled", at least 48 pixels tall and as wide as the strip, lies over the top of the months, where the strip would be, for the length of the drag
    And it is highlighted like the strip, its heading in the page's text colour, and a drop on it unschedules the card as a drop on the strip does
    And nothing on the board moves and the months keep their scroll position when the zone shows and when it goes
    And the list's top edge band, which scrolls it during a drag, starts below the zone

  Scenario: Release a strip card on the strip
    Given a card in the Unscheduled strip is being dragged
    When it is released on the strip
    Then the strip is not highlighted, nothing is written and no card is marked

  Scenario: Unschedule from the panel or with U
    Given the panel of a publication with nothing sent
    Then after Lock it shows Unschedule, inactive while the publication has no date, lock or profile
    When the user presses Unschedule, or U on the outlined card
    Then the unschedule operation runs as for a drop on the strip, without a glide: every card redraws at its new place at once
    And the panel stays open on the publication, now in the strip, and its Profile reads "Custom / unassigned"
    And a publication with something sent shows no Unschedule, and U on its card says "<name> cannot be unscheduled: something was sent for it"
    And while a save, a generation or a publish run is under way nothing is written and the status line says so in the words of a move

  Scenario: Report a refused unschedule
    When the unschedule operation refuses, like for a card an unresolved publish attempt holds
    Then publications.json is unchanged, nothing glides, no card is marked and the status line reads "Could not unschedule <name>: <reason>"
    And a refused unschedule or drop leaves the card's entered date and time available for retry
    And a successful unschedule or drop clears only the input it superseded, not newer edits

  Scenario: Show what an unschedule changed
    When an unschedule succeeds and the store reloads
    Then the status line reads "<name> unscheduled; <n> others rescheduled", saying "1 other" for one and nothing for none, counted as for a move, and never names tiers and price
    And every card placed differently has the moved outline and caption, the unscheduled card in the strip reading "from <Ddd D>"

  Scenario: Cut a glide short
    Given cards are gliding after a move
    When the user drops a card, presses Refresh or changes tab
    Then every card is drawn at its final place at once with its moved marker
    And a drop that moves a card then clears the markers, Refresh's reload clears them, and a tab change keeps them
    And any other store reload during the glide ends it without markers

  Scenario: Keep the markers until the next reload or drop
    Given cards marked by a move
    When the user scrolls, selects a card, opens the panel or the viewer, or presses Tab
    Then the markers stay
    And they clear at the next drop or the next store reload: Refresh, another save, a generated record or the end of a generation, or the end of a publish run

  Scenario: Ignore a move reply after a newer reload
    Given a reload was requested after a drop
    When the move's reply arrives
    Then nothing glides, it marks nothing and sums nothing up, and the app reloads the store again

  Scenario: Load card thumbnails near the viewport
    When cards, Unscheduled strip cards included, come within one thumbnail of the viewport
    Then at most four Calendar thumbnails load at once and more load as places free up
    And other tabs' loaders never load a Calendar card
    When Calendar reloads after a save, including DeviantArt selection, Lock or options, a move or Refresh
    Then unchanged card thumbnails and the open panel's preview stay visible without reloading
    And artwork whose resolved path or recorded hash changed loads again only near the viewport or in the open panel
    And artwork that can no longer be resolved shows Artwork unavailable instead of its previous preview

  Scenario: Place a picked plan near midnight
    Given a platformless publication with a saved date override on different days in UTC and the configured schedule timezone
    When Calendar places its card
    Then both the cell and displayed time use the override in the configured schedule timezone, not the submission timestamp

  Scenario: First opening starts on today's week
    Given months of history before the current month
    When Calendar is first shown in a session
    Then the week containing today in the configured schedule timezone is at the top of the list, with earlier months above it out of view
    And if today cannot be placed, the list starts at the top

  Scenario: Bucket a card near midnight
    Given a publication with something sent, no date override and a submission timestamp on different dates in UTC and the schedule timezone
    When Calendar places the card
    Then the day is the submission date in the configured schedule timezone

  Scenario: Two records share a basename
    Given two publications record different hashes for identically named artwork
    When their cards show
    Then each shows only its own artwork or recorded preview
    And an unresolvable row shows Artwork unavailable with its reason in the panel

  Scenario: Inspect a nearest prompt match without changing a publication
    Given a card with a nearest prompt match but no valid stored URL
    When the user opens its panel
    Then the candidate prompt is not presented as exact, no URL is guessed and nothing is saved or sent

  Rule: Selecting a delivery does not submit it

    Scenario: Choose platforms independently before editing is finished or after another delivery
      When the user opens any card's panel
      Then DeviantArt and SubscribeStar (selection only) have independent, keyboard-operable checkboxes when owed
      And sent entries are shown, checked and locked, regardless of the platform start date
      And other existing platforms follow in record order and are read-only
      And a selection saves across Refresh without submitting anything

    Scenario: Show delivery statuses and actual URLs
      When the user opens a panel
      Then its delivery controls show sent, ready, incomplete with reasons, failed or unknown, independent of whether the target is selected
      And failed and unknown outcomes show their retry information
      And a sent entry offers Open actual URL only when it has a valid stored HTTP(S) URL

    Scenario: Both platforms start on 1 December
      Given both platforms start on 1 December in the schedule timezone
      When the user opens an artwork sent to DeviantArt on 24 November
      Then DeviantArt shows sent, checked and locked, while SubscribeStar is absent unless already sent
      And an artwork planned for 8 December shows both checkboxes

    Scenario: Only SubscribeStar starts on 1 December
      Given only SubscribeStar starts on 1 December in the schedule timezone
      When the user opens an artwork from 24 November
      Then it has a DeviantArt checkbox, but an unsent SubscribeStar entry is absent and unchanged
      And an explicit tick or untick of the non-owed entry is refused

    Scenario: Select or clear the editable targets of a platform
      When the user changes a toolbar tick-all checkbox
      Then it reflects none, some or all of the platform's editable targets across the store
      And it changes only those targets, leaving non-owed, sent and unresolved targets unchanged
      And it is disabled when no target is editable

    Scenario: Edit the options on a selected pending DeviantArt target
      Given the selected card has an owed pending DeviantArt entry
      Then its price, tiers and galleries use the existing draft and save rules
      And the price label and blank-clears guidance stay visible when the field contains a value
      And clearing DeviantArt selection, from the panel or toolbar, is refused if it would strand unsaved options; Save options or Discard option edits resolves the draft first
      And before choosing or dropping onto a different profile, the user must save or discard that card's unsaved options so they cannot overwrite the new defaults
      And a date change that would move an owed draft before DeviantArt's start date is refused until the draft is saved or discarded
      And another operation, an active run or an unresolved attempt on the card locks the options
      And switching cards or closing a panel saves both drafts before leaving, even when only one is dirty; a failed save keeps the panel, draft and error visible
      And changing tabs, closing the window and explicitly publishing flush drafts first, including metadata typed while options are saving; an invalid draft does not dispatch
      And if another writer moved a draft's card before the start date, saving its options is refused; the draft can still be discarded and does not block clearing other cards' selections

  Rule: Only an explicit publish can send to DeviantArt

    Scenario: Publish the ready DeviantArt targets
      When the user presses Publish ready (N) in the toolbar
      Then N counts only checked, sendable DeviantArt targets, based on their saved date, title and description
      And only those targets are sent, after fresh-store admission
      And each checked, owed, incomplete DeviantArt target gets a line "<file> — skipped: <reasons>" in store order
      And the reasons are "no publication date", "no title", "no description" and "title over 50 characters", joined by ", "
      And the lines persist until the next press or a Refresh that reloads
      And with only incomplete targets checked, Publish ready (0) produces skips but starts no worker

    Scenario: A checked DeviantArt entry before DeviantArt's start date
      Given the only checked pending DeviantArt entry predates its platform start date
      Then Publish ready (0) is disabled with "No pending registered deliveries selected"
      And no skip line is shown and nothing is sent

    Scenario: Recover without submitting
      Given a publish attempt is unresolved
      Then the toolbar prevents publishing and offers a warning that opens the affected card
      And the panel shows the complete, separately labelled attempt ID and publication UUID without widening the panel
      And it shows any comparison or verification errors, with explicit recovery actions as permitted
      And a missing or foreign card does not hide the warning or attach it to the wrong publication
      And only a matching local card's selections and options are locked after receipt status is known; a foreign receipt blocks publishing but does not lock a card with the same UUID
      When the user reconciles, refreshes or restarts
      Then nothing is automatically sent; a verified delivery is locked, and confirming non-submission permits a later explicit retry

    Scenario: Close, refresh, submit again or cancel during publishing
      Given a delivery is in progress
      Then Refresh, a second publish and dragging are refused
      And Cancel after current lets the current durable outcome land but does not start later targets
      And a close request offers Wait or Cancel, and no route exits before the durable result and worker cleanup
      And the toolbar keeps run results and worker diagnostics visible
