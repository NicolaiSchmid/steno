//! June mode through the host: the `settings.june` topic, sign-in and
//! sign-out, starting and stopping the sync, the consent per voice profile, and a delete here reaching
//! June. The June service is `FakeJune`; the sync itself is tested in
//! `steno-june`.

mod common;

use common::*;
use steno_bridge::{
    BridgeHost, BridgeTopic, JuneConsentKind, JuneConsentParams, JuneSignInMethod,
    JuneSignInParams, MeetingIdParams,
};
use steno_host::services::JuneVoice;

#[test]
fn sign_in_publishes_the_account_and_a_refusal_is_the_section_s_error() {
    let harness = Harness::builder().with_june().build();
    let june = harness.fakes.june.clone().unwrap();
    *june.refuse.lock().unwrap() = Some("the sign-in was cancelled".to_owned());
    harness
        .host
        .settings_june_sign_in(JuneSignInParams {
            method: JuneSignInMethod::Google,
        })
        .unwrap();
    let refused = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert_eq!(refused["signedIn"], false);
    assert_eq!(refused["error"], "Steno could not sign in to June.");
    assert_eq!(refused["errorDetails"], "the sign-in was cancelled");

    *june.refuse.lock().unwrap() = None;
    harness
        .host
        .settings_june_sign_in(JuneSignInParams {
            method: JuneSignInMethod::Email,
        })
        .unwrap();
    let signed_in = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert_eq!(signed_in["signedIn"], true);
    assert_eq!(signed_in["subtitle"], "Signed in as ada@example.com");
    assert!(signed_in.get("error").is_none());
    assert_eq!(
        *june.sign_ins.lock().unwrap(),
        [JuneSignInMethod::Google, JuneSignInMethod::Email]
    );
}

#[test]
fn sign_out_asks_first() {
    let declining = Harness::builder().with_june().confirm(false).build();
    let june = declining.fakes.june.clone().unwrap();
    june.state.lock().unwrap().signed_in = true;
    assert!(!declining.host.settings_june_sign_out().unwrap().confirmed);
    assert!(june.state.lock().unwrap().signed_in);

    let confirming = Harness::builder().with_june().build();
    let june = confirming.fakes.june.clone().unwrap();
    june.state.lock().unwrap().signed_in = true;
    assert!(confirming.host.settings_june_sign_out().unwrap().confirmed);
    assert!(!june.state.lock().unwrap().signed_in);
    assert_eq!(
        confirming.sink.last(BridgeTopic::SettingsJune).unwrap()["subtitle"],
        "Local only"
    );
}

#[test]
fn signed_in_asks_to_sync_and_stopping_asks_first() {
    let harness = Harness::builder().with_june().build();
    let june = harness.fakes.june.clone().unwrap();
    june.state.lock().unwrap().signed_in = true;
    harness.host.june_changed();
    assert_eq!(
        harness.sink.last(BridgeTopic::SettingsJune).unwrap()["syncing"],
        false
    );
    harness.host.settings_june_start_sync().unwrap();
    assert_eq!(
        harness.sink.last(BridgeTopic::SettingsJune).unwrap()["syncing"],
        true
    );
    assert!(harness.host.settings_june_stop_sync().unwrap().confirmed);
    let stopped = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert_eq!(stopped["syncing"], false);
    assert_eq!(stopped["signedIn"], true);

    let declining = Harness::builder().with_june().confirm(false).build();
    let june = declining.fakes.june.clone().unwrap();
    {
        let mut state = june.state.lock().unwrap();
        state.signed_in = true;
        state.syncing = true;
    }
    assert!(!declining.host.settings_june_stop_sync().unwrap().confirmed);
    assert!(june.state.lock().unwrap().syncing);
}

#[test]
fn starting_to_sync_signed_out_is_the_section_s_error() {
    let harness = Harness::builder().with_june().build();
    harness.host.settings_june_start_sync().unwrap();
    let refused = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert_eq!(refused["syncing"], false);
    assert_eq!(refused["error"], "Steno could not start syncing with June.");
}

#[test]
fn consent_is_recorded_and_withdrawn_per_voice() {
    let harness = Harness::builder()
        .with_june()
        .seed(|_, fakes| {
            let june = fakes.june.as_ref().unwrap();
            let mut state = june.state.lock().unwrap();
            state.signed_in = true;
            state.syncing = true;
            drop(state);
            *june.voices.lock().unwrap() = vec![JuneVoice {
                person_id: uuid(0x34),
                name: "Lena".to_owned(),
                is_me: false,
                consent: None,
                in_june: false,
            }];
        })
        .build();
    harness
        .host
        .settings_june_set_consent(JuneConsentParams {
            person_id: uuid(0x34),
            consent: Some(JuneConsentKind::Confirmed),
        })
        .unwrap();
    let after = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert_eq!(after["profiles"][0]["consent"], "confirmed");
    harness
        .host
        .settings_june_set_consent(JuneConsentParams {
            person_id: uuid(0x34),
            consent: None,
        })
        .unwrap();
    let withdrawn = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert!(withdrawn["profiles"][0].get("consent").is_none());
}

#[test]
fn signed_out_shows_no_profiles() {
    let harness = Harness::builder()
        .with_june()
        .seed(|_, fakes| {
            *fakes.june.as_ref().unwrap().voices.lock().unwrap() = vec![JuneVoice {
                person_id: uuid(0x34),
                name: "Lena".to_owned(),
                is_me: false,
                consent: None,
                in_june: false,
            }];
        })
        .build();
    let snapshot = harness.snapshot(BridgeTopic::SettingsJune);
    assert_eq!(snapshot["profiles"], serde_json::json!([]));
}

#[test]
fn a_meeting_deleted_here_is_reported_to_june() {
    let harness = Harness::builder().with_june().seed(populate_sample).build();
    let _ = harness.snapshot(BridgeTopic::MeetingsList);
    let meeting = sample_meeting().id;
    assert!(
        harness
            .host
            .meetings_delete(MeetingIdParams {
                meeting_id: meeting,
            })
            .unwrap()
            .confirmed
    );
    assert_eq!(
        *harness.fakes.june.as_ref().unwrap().deleted.lock().unwrap(),
        [meeting]
    );
}

/// A consent the sync changed in the background reaches Settings on the
/// next pass, with no store change.
#[test]
fn voices_follow_the_sync_s_consents() {
    let harness = Harness::builder()
        .with_june()
        .seed(|_, fakes| {
            let june = fakes.june.as_ref().unwrap();
            june.state.lock().unwrap().signed_in = true;
            *june.voices.lock().unwrap() = vec![JuneVoice {
                person_id: uuid(0x34),
                name: "Lena".to_owned(),
                is_me: false,
                consent: Some(JuneConsentKind::Confirmed),
                in_june: true,
            }];
        })
        .build();
    let june = harness.fakes.june.clone().unwrap();
    june.voices.lock().unwrap()[0].consent = None;
    june.state.lock().unwrap().voices_revision = 1;
    harness.host.reload_pass();
    let snapshot = harness.sink.last(BridgeTopic::SettingsJune).unwrap();
    assert!(snapshot["profiles"][0].get("consent").is_none());
}

/// A June receipt names no folder: Reveal stays off for it.
#[test]
fn a_june_receipt_is_not_revealed() {
    let harness = Harness::builder().with_june().seed(populate_sample).build();
    let meeting = sample_meeting().id;
    harness
        .store
        .save_delivery(&steno_core::Delivery {
            id: steno_core::Delivery::id_for(meeting, "june"),
            meeting_id: meeting,
            destination_id: "june".to_owned(),
            status: steno_core::DeliveryStatus::Delivered,
            last_attempt_at: Some(now()),
            receipt: Some(steno_core::DeliveryReceipt {
                root: "https://june.test#user_1".to_owned(),
                folder: "516eade8-40e5-4434-8aaf-9214a21a604e".to_owned(),
                files: Vec::new(),
                renderer_version: 1,
                warnings: Vec::new(),
                remote: Some(steno_core::RemoteItem {
                    item_id: "516eade8-40e5-4434-8aaf-9214a21a604e".to_owned(),
                    revision: 1,
                    content_sha256: vec![0; 32],
                }),
            }),
        })
        .unwrap();
    harness.host.store_changed();
    let detail = harness.snapshot(BridgeTopic::MeetingDetail);
    assert_eq!(detail["export"]["canReveal"], false, "{detail}");
}
