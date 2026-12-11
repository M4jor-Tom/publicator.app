Feature: Scheduling publications

  Rule: Weekly slots follow the timezone in the data directory's [schedule] settings

    Scenario: A weekly slot crosses a daylight-saving change
      Given no timezone override and a Tuesday 20:00 profile
      When the clock changes in Europe/Paris
      Then the slot is still at 20:00 Paris time, regardless of the computer's timezone

  Rule: Repacking assigns automatic dates in stored order, within capacity

    Scenario: A partially delivered publication counts once
      Given the next two weekly slots each have capacity for two publications
      And a publication in the first slot has two published_or_scheduled deliveries
      And undelivered automatic publications A and B follow it in that order
      When dates are repacked
      Then the delivered publication keeps its date
      And A gets the remaining place in the first slot
      And B gets the second slot

    Scenario: Manual pins may exceed capacity
      Given two publications pinned to the same one-place slot
      When dates are repacked
      Then both keep their dates and no automatic publication gets that slot

    Scenario: All 52 weekly slots are full
      Given reserved publications fill every slot in a profile's 52-week horizon
      When dates are repacked for another automatic publication on that profile
      Then it has no suggested date and the reserved dates do not move

    Scenario: A send in flight or unresolved holds its date
      Given an automatic publication is named by an unresolved publish attempt
      And an earlier slot is free
      When picking, deleting or editing another publication repacks the dates
      Then the held publication keeps its date and its slot's capacity
      And while another process holds the publisher lock, the pick, delete or edit fails as busy and writes nothing

  Rule: A publication without a profile is in no queue

    Scenario: Pick assigns the first profile
      Given the profiles "default" and "other", in that order
      When the user picks an image
      Then its new publication has the profile "default" and the first free place of its queue

    Scenario: Repacking leaves a publication without a profile alone
      Given an undelivered, unlocked publication without a profile, dated or not
      When picking, deleting or editing another publication repacks the dates
      Then it gets no profile, keeps its date or lack of one and stays unlocked
      And when dated on a slot it holds its place before that slot's queue, like a publication whose profile was removed

  Rule: A custom date without a profile is locked with no profile

    Scenario: Date an unscheduled publication by hand
      Given a publication without a date, lock or profile
      When the user saves a custom date for it, or drops it on a day without a slot
      Then it is locked on that date and still has no profile
      And unlocking it only clears the lock: it keeps its date
      And choosing a profile, or a drop on a slot's place, puts it in that profile's queue

  Rule: Unscheduling removes a publication's date, lock and profile

    Background:
      Given the profile "default" has Tuesday 20:00 slots with two places each
      And unlocked publications A and B fill Dec 8, C is locked on Dec 15 beside D, and E is on Dec 22

    Scenario: Unschedule a queue member
      When A is unscheduled
      Then A has no date, lock or profile and shows in the Calendar's Unscheduled strip
      And the slots are Dec 8 [B D], Dec 15 [C* E]: the queue moves up and C keeps its date
      And A's title, description, platforms and DeviantArt tiers, price and galleries are unchanged

    Scenario: Unschedule a locked publication
      When C is unscheduled
      Then C has no date, lock or profile and the slots are Dec 8 [A B], Dec 15 [D E]

    Scenario: An unscheduled publication stays unscheduled
      Given A is unscheduled
      When the user picks another image, deletes or moves another publication
      Then A still has no date, lock or profile

    Scenario: Unschedule an unscheduled publication
      Given A is unscheduled
      When A is unscheduled again
      Then nothing is written: publications.json is byte-identical

    Scenario Outline: Refuse to unschedule
      Given <state>
      When the publication is unscheduled
      Then the change is refused with <error> and the store is unchanged

      Examples:
        | state                                                   | error                   |
        | the publication has a published_or_scheduled apparition | "locked after delivery" |
        | an unresolved attempt names the publication             | reconciliation required |
        | another publisher holds the publisher lock              | busy                    |
        | a publish run or the image's generation is active       | busy                    |

  Rule: A user can pin or release a date without selecting a platform

    Scenario: Save a date outside the preset slots
      Given an undelivered publication with no platform selected
      When the user saves a custom time outside the preset slots with Save custom in its Calendar panel
      Then the publication is pinned at that exact time with no platform selected
      And later repacking does not move it

    Scenario: Choose a profile in the Calendar panel
      Given an undelivered publication, pinned, automatic or in the Unscheduled strip, on any profile
      When the user chooses a configured profile in its Calendar panel, even its current one
      Then the pin is cleared and the publication goes to the end of that profile's queue
      And it gets the first available slot after every other publication in that queue

    Scenario: The saved preset no longer exists
      Given a publication has a saved date for a removed preset
      When dates are repacked
      Then its saved date and profile name are unchanged
      And the Calendar panel's Profile shows "Custom / unassigned" rather than selecting a different profile

    Scenario: A delivered publication's date is locked
      Given a publication with a published_or_scheduled apparition
      When a profile, custom date, lock or unlock is saved for it
      Then the save is refused as "locked after delivery" and the store is unchanged
      And its Calendar panel offers none of these controls

  Rule: A move reorders a profile's queue and repacks it; a lock pins a publication where it is

    Background:
      Given the profile "default" has Tuesday 20:00 slots with two places each
      And unlocked publications A, B, C, D and E fill Dec 8 [A B], Dec 15 [C D] and Dec 22 [E]

    Scenario: Move to a place in a slot
      When E is moved to the first place of Dec 8
      Then the slots are Dec 8 [E A], Dec 15 [B C] and Dec 22 [D]

    Scenario: The others flow around a locked publication
      Given C is locked on Dec 15
      When E is moved to the first place of Dec 8
      Then the slots are Dec 8 [E A], Dec 15 [C* B] and Dec 22 [D]

    Scenario: Move to a day outside the profile's slots
      When A is moved to Saturday Dec 12
      Then A is locked on Dec 12 at 20:00 and keeps the profile "default"
      And the slots are Dec 8 [B C], Dec 15 [D E] and Dec 22 is empty

    Scenario: Move to a free slot beyond the end of the queue
      When A is moved to the first place of Jan 5
      Then A is locked on Jan 5, since packing would pull it back to Dec 22
      And the slots are Dec 8 [B C], Dec 15 [D E] and Dec 22 is empty

    Scenario: Move to another profile's slot
      Given the profile "other" has Thursday 20:00 slots with P and Q on Dec 10 and R on Dec 17
      When B is moved to the second place of Dec 10
      Then B's profile is "other" and the slots are Dec 10 [P B] and Dec 17 [Q R]
      And the "default" queue moves up to Dec 8 [A C], Dec 15 [D E]

    Scenario: The target place is held by a publication that cannot move
      Given C is locked on Dec 15
      When E is moved to the first place of Dec 15
      Then E takes the next place after C: Dec 15 [C* E] and Dec 22 [D]
      And when a slot is full of locked, delivered or held publications, the next place is in a later slot and E stays unlocked

    Scenario: A locked publication moved onto a full slot
      Given A and B are locked on Dec 8 and X is locked on Dec 29
      When X is moved to a place of Dec 8
      Then X stays locked on Dec 8 beyond the slot's capacity and no other publication moves

    Scenario: Lock and unlock
      When the user locks C
      Then C keeps Dec 15 and later repacking does not move it
      When the user unlocks a publication pinned on Wednesday Dec 9
      Then it returns to its profile's queue before the first publication dated on or after Dec 9
      And packing gives it the first place of Dec 15

    Scenario: A publication without a planned date cannot be locked
      Given a publication whose saved profile no longer exists and that has no date
      When the user locks it
      Then the lock is refused as invalid and the store is unchanged

    Scenario Outline: Refuse a move, lock or unlock
      Given <state>
      When the publication is moved, locked or unlocked
      Then the change is refused with <error> and the store is unchanged

      Examples:
        | state                                                   | error                   |
        | the target slot or day is in the past                   | invalid                 |
        | the target place is not a place of the profile's slots  | invalid                 |
        | the publication has a published_or_scheduled apparition | "locked after delivery" |
        | an unresolved attempt names the publication             | reconciliation required |
        | another publisher holds the publisher lock              | busy                    |

    Scenario: A typed custom date may still be in the past
      When the user saves a custom date before now
      Then the publication is pinned at that time
