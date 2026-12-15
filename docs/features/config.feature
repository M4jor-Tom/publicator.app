Feature: Data-directory configuration

  Rule: Each data directory has exactly one publication database

    Scenario: Select a data directory from elsewhere
      Given --data-dir selects a directory with publicator.toml and publications.json
      When the UI or CLI opens the store
      Then it uses that directory's publications.json, artwork roots, tags, prompt archive and DeviantArt allow-lists
      And the schema, worker and publishing skill come from the application package
      And a write there does not change another data directory's database

    Scenario: Refuse alternate database paths
      Given the user passes the former --json option, or publications.json is a symlink
      When the UI or CLI starts
      Then it refuses before reading or writing any publication file
      And the link and its target, if any, are unchanged

    Scenario: Start without an explicit directory or config
      Given no --data-dir and no publicator.toml in the working directory
      When Publicator starts
      Then it uses the working directory and the configuration defaults
      And publishing opens a visible browser unless the CLI forces --headless

    Scenario: Enable headless publishing in the config
      Given [browser].headless is true
      When the user publishes from the UI or CLI without an override
      Then the browser runs headless

    Scenario: Leave SubscribeStar unconfigured
      Given publicator.toml has no [subscribestar] table
      When the configuration is loaded
      Then no SubscribeStar settings are exposed
      And DeviantArt allow-lists, schedule and publishing behave as before

    Scenario: Configure SubscribeStar
      Given [subscribestar] sets base_url, tiers, tags and a [subscribestar.profile_tiers] table keyed by [schedule] profile names
      When the configuration is loaded
      Then base_url, tiers and tags are exposed in their configured order
      And each profile_tiers entry lists its tiers, where [] means Public Post

    Scenario Outline: Set a platform's inclusion start date
      Given [schedule].timezone is Europe/Paris
      And [<table>].inclusion_start_date = <value>
      When the configuration is loaded
      Then the <table> start date is the instant 2026-11-30T23:00:00Z
      And a publication dated before it is not owed to <table>, one dated at or after it is

      Examples:
        | table         | value               |
        | deviantart    | 2026-12-01T00:00:00 |
        | subscribestar | 2026-12-01          |

    Scenario: Leave a platform's inclusion start date unset
      Given [deviantart] or [subscribestar] has no inclusion_start_date
      When the configuration is loaded
      Then that platform has no start date and every publication counts for it

    Scenario Outline: Resolve an inclusion start date across a daylight-saving change
      Given [schedule].timezone is Europe/Paris
      And [deviantart].inclusion_start_date = <wall>, <change>
      When the configuration is loaded
      Then the start date is <instant>, exactly as a schedule slot at that wall time

      Examples:
        | wall                | change                           | instant              |
        | 2026-03-29T02:30:00 | skipped when the clocks go on    | 2026-03-29T01:30:00Z |
        | 2026-10-25T02:30:00 | repeated when the clocks go back | 2026-10-25T00:30:00Z |

  Rule: Invalid input fails before mutation or provider work

    Scenario Outline: Reject bad settings before using the store
      Given publicator.toml contains <error>
      When the configuration is loaded
      Then the error is reported instead of silently using defaults
      And an inclusion_start_date error names [deviantart].inclusion_start_date or [subscribestar].inclusion_start_date

      Examples:
        | error                                        |
        | invalid TOML                                 |
        | a non-boolean browser.headless               |
        | an invalid schedule timezone or weekday      |
        | an invalid slot hour or capacity             |
        | empty or duplicate schedule profiles         |
        | a profile with an unconfigured tier/gallery  |
        | a declared prompt grammar without version    |
        | a missing or non-HTTP(S) subscribestar URL   |
        | empty or duplicate subscribestar tiers/tags  |
        | profile_tiers with an unknown profile        |
        | profile_tiers with an unconfigured tier      |
        | profile_tiers repeating a tier               |
        | an inclusion_start_date given as a string, number, boolean or array |
        | an inclusion_start_date with a UTC offset, or a time without a date |

    Scenario: Optional prompt lookup is not configured
      Given no prompt archive is configured
      When the user opens Pick
      Then prompt lookup is disabled and no filename grammar is guessed

    Scenario: Narrow the search at runtime
      Given publicable roots A and B are configured
      When the user selects only B for this search
      Then Pick searches B without changing publicator.toml or accepting an arbitrary root
