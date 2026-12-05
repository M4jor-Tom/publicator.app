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

  Rule: A user can pin or release a date without selecting a platform

    Scenario: Save a date outside the preset slots
      Given an undelivered publication with no platform selected
      When the user saves a custom time outside the preset slots
      Then the publication is pinned at that exact time with no platform selected
      And later repacking does not move it

    Scenario Outline: Return a pinned publication to automatic allocation
      Given an undelivered publication with a manually pinned date
      And the profile has an available slot
      When the user chooses <choice>
      Then the pin is cleared and the publication gets the first available slot for that profile

      Examples:
        | choice                      |
        | a configured preset         |
        | the default date suggestion |

    Scenario: The saved preset no longer exists
      Given a publication has a saved date for a removed preset
      When dates are repacked
      Then its saved date and profile name are unchanged
      And the Schedule tab shows the date as custom rather than selecting a different preset

    Scenario: A delivered publication's date is locked
      Given a publication with a published_or_scheduled apparition
      When the user saves a preset, custom or suggested date
      Then the save is refused as "locked after delivery" and the store is unchanged
