use super::*;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use codex_login::AuthCredentialsStoreMode;
use codex_login::AuthKeyringBackendKind;
use codex_login::save_auth;
use codex_protocol::openai_models::ModelAccessPrograms;
use codex_protocol::openai_models::ModelVisibility;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

fn import(config: &AuthConfig, id: &str) -> AccountId {
    let claims = json!({
        "email": format!("{id}@example.com"),
        "https://api.openai.com/auth": {"chatgpt_account_id": id, "chatgpt_user_id": id}
    });
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
    let auth = serde_json::from_value(json!({
        "tokens": {
            "id_token": format!("e30.{payload}.sig"),
            "access_token": id, "refresh_token": "refresh", "account_id": id
        },
        "last_refresh": "2099-01-01T00:00:00Z"
    }))
    .unwrap();
    save_auth(
        &config.codex_home,
        &auth,
        config.auth_credentials_store_mode,
        config.keyring_backend_kind,
    )
    .unwrap();
    AccountStore::new(config.codex_home.clone())
        .import_current(
            Some(id.to_string()),
            config.auth_credentials_store_mode,
            config.keyring_backend_kind,
        )
        .unwrap()
        .id
}

#[tokio::test]
async fn picker_distinguishes_enrollment_from_selected_model_support() {
    use CyberAccessProgram::DaybreakBlue;
    use CyberAccessProgram::DaybreakRed;
    use CyberAccessProgram::Standard;

    let root = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    let provider = ModelProviderInfo::create_openai_provider(Some(server.uri()));
    let config = AuthConfig {
        codex_home: root.path().to_path_buf(),
        auth_credentials_store_mode: AuthCredentialsStoreMode::File,
        keyring_backend_kind: AuthKeyringBackendKind::default(),
        automatic_account_selection: Default::default(),
        forced_login_method: None,
        chatgpt_base_url: Some(server.uri()),
        forced_chatgpt_workspace_id: None,
        managed_auth_policy: Default::default(),
        auth_route_config: codex_login::test_support::transport_default_auth_route_config(),
    };
    let mut base = codex_models_manager::bundled_models_response()
        .unwrap()
        .models
        .remove(0);
    base.visibility = ModelVisibility::List;
    let model = |slug: &str, priority, cyber| {
        let mut entry = base.clone();
        entry.slug = slug.into();
        entry.priority = priority;
        entry.available_access_programs = Some(ModelAccessPrograms {
            cyber,
            daybreak_availability: Default::default(),
        });
        entry
    };
    let blue = import(&config, "blue");
    let reversed = import(&config, "reversed");
    let red = import(&config, "red");
    let standard = import(&config, "standard");
    let empty = import(&config, "empty");
    let offline = import(&config, "offline");
    for (account, first, second) in [
        ("blue", vec![DaybreakRed], vec![DaybreakBlue]),
        ("reversed", vec![DaybreakBlue], vec![DaybreakRed]),
        ("red", vec![DaybreakRed], vec![]),
        ("standard", vec![], vec![]),
        ("empty", vec![], vec![]),
    ] {
        let default = if account == "empty" {
            vec![]
        } else {
            vec![Standard]
        };
        let catalog = json!({"models": [
            model("default", 0, default),
            model("first", 1, first),
            model("second", 2, second),
        ]});
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("chatgpt-account-id", account))
            .and(header("authorization", format!("Bearer {account}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(header("chatgpt-account-id", "offline"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    let mut other_route = config.clone();
    other_route.chatgpt_base_url = Some("https://chatgpt.com/backend-api".into());
    assert!(
        accounts_daybreak(&other_route, [&blue], &provider, Some("selected"))
            .await
            .is_empty()
    );
    use DaybreakStatus::Blue;
    use DaybreakStatus::Red;
    use DaybreakStatus::Unavailable;
    use DaybreakStatus::Unknown;
    let status = |enrollment, selected_model| AccountDaybreak {
        enrollment,
        selected_model,
    };
    let statuses = accounts_daybreak(
        &config,
        [&blue, &reversed, &red, &standard, &empty, &offline],
        &provider,
        Some("default"),
    )
    .await;
    assert_eq!(
        statuses,
        HashMap::from([
            (blue.clone(), status(Blue, Unavailable)),
            (reversed, status(Blue, Unavailable)),
            (red.clone(), status(Red, Unavailable)),
            (standard, status(Unavailable, Unavailable)),
            (empty, status(Unknown, Unknown)),
            (offline, status(Unknown, Unknown)),
        ])
    );

    // Reuse each account's own cache and require an exact model match for activation.
    for (slug, expected) in [
        (None, Unavailable),
        (Some("first-preview"), Unknown),
        (Some("first"), Red),
    ] {
        assert_eq!(
            accounts_daybreak(&config, [&blue, &red], &provider, slug).await,
            HashMap::from([
                (blue.clone(), status(Blue, expected)),
                (red.clone(), status(Red, expected))
            ])
        );
    }
}
