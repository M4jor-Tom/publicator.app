Feature: Factory queue
  Scenario: An issue blocked by an open issue waits without a slot
    Given an open factory issue without a job is blocked by an open issue #27
    When the factory lists its queue
    Then the issue is a wait row noting "blocked by #27"
    And it takes no concurrency slot, so other new issues still start

  Scenario: An issue starts once its blockers are closed
    Given an open factory issue without a job whose only blocker is closed
    When the factory lists its queue
    Then the issue is a new row

  Scenario: Creating a job for a blocked issue is refused
    Given an open factory issue is blocked by an open issue #27
    When the factory creates a job for it
    Then creation fails with "blocked by #27" and no job folder is written
