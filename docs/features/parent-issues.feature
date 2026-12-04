Feature: Parent issues close with their last sub-issue
  Scenario: Closing the last open sub-issue closes the parent
    Given an open parent issue whose other sub-issues are closed
    When its last open sub-issue closes
    Then the parent closes as completed
    And its comment names the sub-issue that closed last

  Scenario: A parent with an open sub-issue stays open
    Given an open parent issue with another sub-issue still open
    When one of its sub-issues closes
    Then the parent stays open without a comment

  Scenario: An issue without a parent closes nothing
    Given an issue that has no parent
    When it closes
    Then no issue is closed and the run succeeds

  Scenario: A chain of nested issues closes all the way up
    Given a child that is its parent's last open sub-issue
    And that parent is the grandparent's last open sub-issue
    When the child closes
    Then the parent closes and then the grandparent closes in the same run
    And each comment names the issue that completed it

  Scenario: A parent that is already closed is left alone
    Given a closed parent issue
    When its last sub-issue closes
    Then the parent is neither closed again nor commented on
