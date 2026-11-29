use super::*;
use pretty_assertions::assert_eq;

fn account_candidate(id: &str, automation_enabled: bool) -> AccountCandidate {
    AccountCandidate {
        id: serde_json::from_value(id.into()).expect("account id"),
        display_label: format!("{id}@example.com"),
        priority: 0,
        enabled: true,
        automation_enabled,
        usage_limit_resets_at: None,
        blocked: false,
    }
}

#[test]
fn startup_picker_candidates_are_sorted_alphabetically_by_label() {
    let mut charlie = account_candidate("acct_c", /*automation_enabled*/ true);
    charlie.display_label = "Charlie@example.com".to_string();
    let mut alice = account_candidate("acct_a", /*automation_enabled*/ true);
    alice.display_label = "alice@example.com".to_string();
    let mut bob = account_candidate("acct_b", /*automation_enabled*/ true);
    bob.display_label = "Bob@example.com".to_string();
    let mut bob_again = account_candidate("acct_b2", /*automation_enabled*/ true);
    bob_again.display_label = "bob@example.com".to_string();
    let mut candidates = vec![charlie, alice, bob, bob_again];

    sort_candidates_alphabetically(&mut candidates);

    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect::<Vec<_>>(),
        ["acct_a", "acct_b", "acct_b2", "acct_c"]
    );
}

#[test]
fn mode_less_bedrock_access_keys_protect_root_auth() {
    let auth = serde_json::from_str(
        r#"{"bedrock_access_keys":{"access_key_id":"access-key-id","secret_access_key":"secret-access-key"}}"#,
    )
    .unwrap();
    assert!(!root_auth_allows_selection(&auth, /*automatic*/ true));
}

fn startup_account(id: &str, usage: Option<AccountUsage>) -> StartupAccount {
    StartupAccount {
        candidate: account_candidate(id, /*automation_enabled*/ true),
        usage,
        in_use: false,
        is_current: false,
    }
}

#[test]
fn automatic_selection_requires_reported_usage_and_account_opt_in() {
    let included = AccountUsage {
        weekly_remaining_percent: Some(98),
        ..Default::default()
    };
    let mut unknown = startup_account("unknown", None);
    let disabled = startup_account("disabled", Some(included));
    let mut enabled = startup_account("enabled", Some(included));
    unknown.is_current = true;
    enabled.in_use = true;
    let mut accounts = [unknown, disabled, enabled];
    accounts[1].candidate.automation_enabled = false;
    assert_eq!(recommended_automatic_index(&accounts), Some(2));
    assert_eq!(recommended_automatic_index(&accounts[..2]), None);
}

#[test]
fn automatic_selection_prefers_included_then_credits_then_exhausted() {
    let exhausted = AccountUsage {
        weekly_remaining_percent: Some(0),
        weekly_exhausted: true,
        available_resets: Some(2),
        ..Default::default()
    };
    let credits = AccountUsage {
        credits_usable: true,
        ..exhausted
    };
    let included = AccountUsage {
        weekly_remaining_percent: Some(1),
        ..Default::default()
    };
    let mut accounts = [
        startup_account("exhausted", Some(exhausted)),
        startup_account("credits", Some(credits)),
        startup_account("included", Some(included)),
    ];
    accounts[1].candidate.blocked = true;
    accounts[1].in_use = true;
    accounts[1].is_current = true;
    assert_eq!(recommended_automatic_index(&accounts), Some(2));
    assert_eq!(recommended_automatic_index(&accounts[..2]), Some(1));
    assert!(!accounts[0].has_usable_capacity());
    assert!(accounts[1].has_usable_capacity());
    accounts[1].candidate.automation_enabled = false;
    assert_eq!(recommended_automatic_index(&accounts[..2]), Some(0));
}

#[test]
fn credits_remain_usable_without_windows_or_when_included_usage_is_denied() {
    let credits = AccountUsage {
        credits_usable: true,
        ..Default::default()
    };
    let included = AccountUsage {
        weekly_remaining_percent: Some(1),
        ..Default::default()
    };
    for usage in [
        credits,
        AccountUsage {
            weekly_remaining_percent: Some(85),
            included_usage_denied: true,
            ..credits
        },
    ] {
        let mut accounts = [
            startup_account("credits", Some(usage)),
            startup_account("included", Some(included)),
        ];
        accounts[1].in_use = true;
        accounts[1].is_current = true;
        assert_eq!(recommended_automatic_index(&accounts), Some(1));
        assert_eq!(recommended_automatic_index(&accounts[..1]), Some(0));
        assert!(accounts[0].has_usable_capacity());
    }
}
