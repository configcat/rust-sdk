#![allow(dead_code)]

use crate::utils::rand_sdk_key;
use configcat::OverrideBehavior::LocalOnly;
use configcat::{Client, ClientBuilder, FileDataSource, PollingMode, User};

mod utils;

#[tokio::test]
async fn evaluation_errors_preserve_fetch_time() {
    let mut server = mockito::Server::new_async().await;
    let (sdk_key, path) = utils::produce_mock_path();
    let fetch = server
        .mock("GET", path.as_str())
        .with_status(200)
        .with_header("ETag", "test-etag")
        .with_body(
            r#"{"f":{
            "valid":{"t":0,"v":{"b":true}},
            "invalid":{"t":0,"v":{}}
        }}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let client = Client::builder(sdk_key.as_str()).base_url(server.url().as_str()).polling_mode(PollingMode::Manual).build().unwrap();
    client.refresh().await.unwrap();
    let fetch_time = client.get_flag_details("valid", None).await.fetch_time;
    assert!(fetch_time.is_some());

    let missing = client.get_flag_details("missing", None).await;
    assert_eq!(missing.error.unwrap().kind, configcat::ErrorKind::SettingKeyMissing);
    assert_eq!(missing.fetch_time, fetch_time);

    let missing_typed = client.get_value_details("missing", false, None).await;
    assert_eq!(missing_typed.error.unwrap().kind, configcat::ErrorKind::SettingKeyMissing);
    assert_eq!(missing_typed.fetch_time, fetch_time);

    let mismatch = client.get_value_details("valid", String::new(), None).await;
    assert_eq!(mismatch.error.unwrap().kind, configcat::ErrorKind::SettingValueTypeMismatch);
    assert_eq!(mismatch.fetch_time, fetch_time);

    let invalid = client.get_flag_details("invalid", None).await;
    assert_eq!(invalid.error.unwrap().kind, configcat::ErrorKind::EvaluationFailure);
    assert_eq!(invalid.fetch_time, fetch_time);

    let details = client.get_all_value_details(None).await;
    assert_eq!(details.len(), 2);
    for detail in details {
        assert_eq!(detail.fetch_time, fetch_time);
        assert_eq!(detail.error.is_some(), detail.key == "invalid");
    }
    fetch.assert_async().await;
}

#[tokio::test]
async fn evaluation_errors_without_download_have_no_fetch_time() {
    let client = Client::builder(rand_sdk_key().as_str()).offline(true).build().unwrap();
    let details = client.get_flag_details("missing", None).await;
    assert_eq!(details.error.unwrap().kind, configcat::ErrorKind::ConfigJsonNotAvailable);
    assert!(details.fetch_time.is_none());
    let typed = client.get_value_details("missing", false, None).await;
    assert!(typed.error.is_some());
    assert!(typed.fetch_time.is_none());

    let local = client_builder().build().unwrap();
    let details = local.get_flag_details("missing", None).await;
    assert_eq!(details.error.unwrap().kind, configcat::ErrorKind::SettingKeyMissing);
    assert!(details.fetch_time.is_none());
}

#[tokio::test]
async fn auto_poll_rejects_zero_interval() {
    let err = Client::builder(rand_sdk_key().as_str()).polling_mode(PollingMode::AutoPoll(std::time::Duration::ZERO)).build().unwrap_err();

    assert_eq!(err.kind, configcat::ErrorKind::InvalidPollingInterval);
}

#[test]
fn auto_poll_requires_tokio_runtime() {
    let err = Client::new(rand_sdk_key().as_str()).unwrap_err();

    assert_eq!(err.kind, configcat::ErrorKind::TokioRuntimeUnavailable);
    assert!(err.message.contains("Tokio runtime"));
}

#[test]
fn clients_without_background_polling_build_without_runtime() {
    for mode in [PollingMode::Manual, PollingMode::LazyLoad(std::time::Duration::from_secs(60))] {
        Client::builder(rand_sdk_key().as_str()).polling_mode(mode).build().unwrap();
    }
    Client::builder(rand_sdk_key().as_str()).offline(true).build().unwrap();
    client_builder().build().unwrap();
}

#[tokio::test]
async fn wait_for_ready_releases_all_concurrent_waiters() {
    use std::future::{poll_fn, Future};
    use std::task::Poll;
    use std::time::Duration;

    let mut server = mockito::Server::new_async().await;
    let (sdk_key, path) = utils::produce_mock_path();
    let fetch = server.mock("GET", path.as_str()).with_status(200).with_header("ETag", "test-etag").with_body(utils::construct_bool_json_payload("flag", true)).expect(1).create_async().await;
    let client = Client::builder(sdk_key.as_str()).base_url(server.url().as_str()).polling_mode(PollingMode::AutoPoll(Duration::from_secs(60))).build().unwrap();
    let first = client.wait_for_ready(Duration::from_secs(5));
    let second = client.wait_for_ready(Duration::from_secs(5));
    let third = client.wait_for_ready(Duration::from_secs(5));
    tokio::pin!(first, second, third);

    // Queue every waiter before yielding to AutoPoll on the current-thread runtime.
    poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        assert!(second.as_mut().poll(cx).is_pending());
        assert!(third.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;

    let (first, second, third) = tokio::join!(first, second, third);

    for result in [first, second, third] {
        assert!(matches!(result.unwrap(), configcat::ClientCacheState::HasUpToDateFlagData));
    }
    fetch.assert_async().await;
}

#[tokio::test]
async fn refresh_respects_runtime_offline_mode() {
    for initially_offline in [false, true] {
        let mut server = mockito::Server::new_async().await;
        let (sdk_key, path) = utils::produce_mock_path();
        let client = Client::builder(sdk_key.as_str()).base_url(server.url().as_str()).polling_mode(PollingMode::Manual).offline(initially_offline).build().unwrap();

        assert_eq!(client.is_offline(), initially_offline);
        client.offline();
        assert!(client.is_offline());

        let no_requests = server.mock("GET", path.as_str()).expect(0).create_async().await;
        let err = client.refresh().await.unwrap_err();

        assert_eq!(err.kind, configcat::ErrorKind::OfflineClient);
        no_requests.assert_async().await;
        no_requests.remove_async().await;

        let fetch = server.mock("GET", path.as_str()).with_status(200).with_header("ETag", "test-etag").with_body(utils::construct_bool_json_payload("flag", true)).expect(1).create_async().await;
        client.online();
        assert!(!client.is_offline());

        client.refresh().await.unwrap();

        fetch.assert_async().await;
        assert!(client.get_value("flag", false, None).await);
    }
}

#[tokio::test]
async fn default_user_flag() {
    let client = client_builder().default_user(User::new("id1")).build().unwrap();
    let details_without_user = client.get_flag_details("disabledFeature", None).await;

    assert_eq!("id1", details_without_user.user.unwrap()[User::IDENTIFIER].to_string().as_str());

    let details = client.get_flag_details("disabledFeature", Some(User::new("id2"))).await;

    assert_eq!("id2", details.user.unwrap()[User::IDENTIFIER].to_string().as_str());
}

#[tokio::test]
async fn default_user_value() {
    let client = client_builder().default_user(User::new("id1")).build().unwrap();
    let details_without_user = client.get_value_details("disabledFeature", false, None).await;

    assert_eq!("id1", details_without_user.user.unwrap()[User::IDENTIFIER].to_string().as_str());

    let details = client.get_value_details("disabledFeature", false, Some(User::new("id2"))).await;

    assert_eq!("id2", details.user.unwrap()[User::IDENTIFIER].to_string().as_str());
}

#[tokio::test]
async fn default_user_set_clear() {
    let client = client_builder().default_user(User::new("id1")).build().unwrap();
    let client = &client;
    let details_without_user = client.get_value_details("disabledFeature", false, None).await;

    assert_eq!("id1", details_without_user.user.unwrap()[User::IDENTIFIER].to_string().as_str());

    client.set_default_user(User::new("id2"));
    assert!(format!("{client:?}").contains("id2"));
    let details_without_user = client.get_value_details("disabledFeature", false, None).await;

    assert_eq!("id2", details_without_user.user.unwrap()[User::IDENTIFIER].to_string().as_str());

    client.clear_default_user();
    assert!(!format!("{client:?}").contains("id2"));
    assert!(!format!("{client:?}").contains("id1"));

    let details_without_user = client.get_value_details("disabledFeature", false, None).await;

    assert!(details_without_user.user.is_none());

    let details = client.get_value_details("disabledFeature", false, Some(User::new("id3"))).await;

    assert_eq!("id3", details.user.unwrap()[User::IDENTIFIER].to_string().as_str());
}

#[tokio::test]
async fn default_value_type_mismatch() {
    let client = client_builder().build().unwrap();
    let value = client.get_value("disabledFeature", "def".to_owned(), None).await;

    assert_eq!(value, "def");
}

#[tokio::test]
async fn get_all_keys() {
    let client = client_builder().build().unwrap();
    let mut keys = client.get_all_keys().await;
    keys.sort();
    let mut exp = vec!["stringSetting", "intSetting", "doubleSetting", "disabledFeature", "enabledFeature"];
    exp.sort();

    assert_eq!(keys, exp);
}

#[tokio::test]
async fn get_all_keys_empty() {
    let client = Client::builder(rand_sdk_key().as_str()).polling_mode(PollingMode::Manual).build().unwrap();
    let keys = client.get_all_keys().await;

    assert!(keys.is_empty());
}

#[tokio::test]
async fn get_all_values() {
    let client = client_builder().build().unwrap();
    let values = client.get_all_values(None).await;

    assert!(!values["disabledFeature"].as_bool().unwrap());
    assert!(values["enabledFeature"].as_bool().unwrap());
    assert_eq!(values["stringSetting"].as_str().unwrap(), "test");
    assert_eq!(values["intSetting"].as_int().unwrap(), 5);
    assert_eq!(values["doubleSetting"].as_float().unwrap(), 1.2);
}

#[tokio::test]
async fn get_all_values_with_user() {
    let client = client_builder().build().unwrap();
    let values = client.get_all_values(Some(User::new("a@matching.com"))).await;

    assert!(values["disabledFeature"].as_bool().unwrap());
}

#[tokio::test]
async fn dbg() {
    let client = client_builder().build().unwrap();

    let exp = r#"Client { options: Options { sdk_key: "local", offline: false, base_url: None, data_governance: Global, http_timeout: 30s, overrides: Some(FlagOverrides { behavior: LocalOnly, .. }), polling_mode: AutoPoll(60s), .. }, default_user: Mutex { data: None, poisoned: false, .. }, .. }"#;
    assert_eq!(format!("{client:?}"), exp);
}

#[test]
fn debug_masks_sdk_key() {
    let sdk_key = "configcat-sdk-1/TEST_KEY-0123456789012/1234567890123456789012";
    let client = Client::builder(sdk_key).offline(true).build().unwrap();
    let debug = format!("{client:?}");

    assert!(debug.contains(r#"sdk_key: "***************/**********************/****************789012""#));
    assert!(!debug.contains(sdk_key));
}

fn client_builder() -> ClientBuilder {
    Client::builder("local").overrides(Box::new(FileDataSource::new("tests/data/test_json_complex.json").unwrap()), LocalOnly)
}
