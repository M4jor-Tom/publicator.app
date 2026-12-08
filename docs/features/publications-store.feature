Feature: Persist publication state in publications.json

  Rule: Every mutation validates a fresh, complete document under the persistent store lock

    Scenario: Concurrent writers change different records
      When each writer acquires the thread and advisory file locks for its mutation
      Then it rereads current bytes and validates before atomically replacing the file
      And unchanged keys retain their order and JSON uses four-space indentation
      And provider and browser work take place outside the mutation lock

    Scenario Outline: Reject an invalid document rather than treating it as an empty queue
      Given the document contains <fault>
      When it is read for mutation
      Then validation fails before the callback and the source bytes are unchanged

      Examples:
        | fault                           |
        | malformed JSON                  |
        | two publications with one UUID  |
        | a non-array apparitions field   |

    Scenario: A publication has no targets
      Given the apparitions field is absent
      When the publication is loaded
      Then it has no targets, just as if the field were an empty array

    Scenario: Recover an uncertain delivery
      Given title, description and date belong to the publication and delivery state belongs to each apparition
      When a send may have reached its platform without a local success record
      Then its durable receipt survives restart and blocks automatic resend until reconciled under the publisher lock
      And retry considers only fresh registered pending targets and skips saved successes

  Rule: Platform selection does not require complete metadata or a date

    Scenario: Save a cell independently
      When DeviantArt or SubscribeStar is selected or cleared
      Then only that platform's pending apparition is added or removed, even with incomplete metadata or no date
      And no selection or delivery changes the publication's fields; delivery is computed from its apparitions, never stored
      And successful deliveries and their URLs are preserved

    Scenario: A profile change resets unsent DeviantArt options
      Given a publication on profile "a" with an unsent DeviantArt target
      When a move or the Calendar panel's Profile puts it on profile "b"
      Then the target's tiers, price and galleries become "b"'s defaults
      And each default "b" does not set is cleared
      And sent entries and other platforms' targets are unchanged
      And the caller is told the options were reset, while a move within "a" resets nothing
      And after a Profile choice that reset them, the status line shows "Tiers and price now follow b"

    Scenario: A delivery or unresolved attempt was recorded since the list loaded
      When a cell or column is changed under the publisher lock
      Then current receipts and the fresh store protect unresolved rows and successful cells
      And a column action skips protected cells and saves changes to the other rows in one validated mutation

  Rule: Deleting a publication does not delete its artwork or its receipts

    Scenario: Delete one undelivered entry
      Given a publication with no successful delivery or unresolved attempt
      When a user confirms deletion in the UI or runs delete-publication for its UUID
      Then only that entry is removed and automatic date suggestions are repacked
      And the artwork is available to Pick again and any resolved receipt remains on disk

    Scenario Outline: Refuse deletion
      Given <protected state>
      When deletion is requested
      Then the entry and artwork are unchanged

      Examples:
        | protected state                                          |
        | another publisher holds the publisher lock               |
        | generation is running for this UUID                      |
        | an unresolved attempt names this UUID                    |
        | any apparition is published_or_scheduled                 |

  Rule: Title, description and date stay editable until the first delivery

    Scenario: Edit in any order
      Given a publication with no published_or_scheduled apparition and no unresolved attempt
      When the user saves its date, title or description in any order, in the UI or through generation
      Then each save persists on its own and changes no other field
      And nothing is sent

    Scenario Outline: Refuse an edit
      Given <protected state>
      When the title, description or date is saved
      Then the save is refused with <error> and the store is unchanged

      Examples:
        | protected state                            | error                   |
        | any apparition is published_or_scheduled   | "locked after delivery" |
        | an unresolved attempt names this UUID      | reconciliation required |
        | another publisher holds the publisher lock | busy                    |

  Rule: Legacy migration is a validated transformation, not title guessing

    Scenario: Recover a partially delivered publication
      Given complete metadata and a legacy date or successful delivery
      When migrating it
      Then its shared date and URLs move to their current fields and no workflow state is inferred
      And no title is inferred from a URL slug or fetched by modifying a browser profile

    Scenario: Read a recognized legacy urlElsePublicationName field
      When migrating its value
      Then a string is accepted, null is treated as absent, and any other type produces a contextual error
