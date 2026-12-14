//! Склейка контролера демонстрації зі Slint-вікном: колбеки → методи
//! контролера, знімки стану → властивості вікна. Логіки захоплення тут немає.

use std::sync::Arc;

use slint::{ComponentHandle, Image, Weak};

use luna_media::VideoProfile;

use super::ShareController;
use super::controller::{Publish, SourceChoice};
use super::provider::{self, StartContext};
use super::view::{ShareView, Stage};
use crate::{MainWindow, ShareStage};

pub fn publisher(window: Weak<MainWindow>) -> Publish {
    let for_view = window.clone();
    Publish {
        view: Arc::new(move |view| {
            let _ = for_view.upgrade_in_event_loop(move |ui| apply(&ui, view));
        }),
        preview: Arc::new(move |buffer| {
            let _ = window.upgrade_in_event_loop(move |ui| {
                ui.set_share_preview(buffer.map(Image::from_rgba8).unwrap_or_default());
            });
        }),
    }
}

pub fn bind(ui: &MainWindow, controller: &ShareController) {
    ui.on_share_open({
        let c = controller.clone();
        move || c.open()
    });
    ui.on_share_begin({
        let c = controller.clone();
        let window = ui.as_weak();
        move |kind, audio, economy| {
            let choice = if kind == "window" {
                SourceChoice::Window
            } else {
                SourceChoice::Screen
            };
            // HWND потрібен лише Windows; береться тут, бо це UI-потік.
            let owner_window = window.upgrade().and_then(|ui| provider::owner_window(&ui));
            let profile = if economy {
                VideoProfile::Economy
            } else {
                VideoProfile::Full
            };
            c.begin(choice, audio, profile, StartContext { owner_window });
        }
    });
    ui.on_share_go_live({
        let c = controller.clone();
        move || c.go_live()
    });
    ui.on_share_stop({
        let c = controller.clone();
        move || c.stop()
    });
    ui.on_share_pause({
        let c = controller.clone();
        move || c.pause()
    });
    ui.on_share_resume({
        let c = controller.clone();
        move || c.resume()
    });
    ui.on_share_retry({
        let c = controller.clone();
        move || c.retry()
    });
    ui.on_share_close({
        let c = controller.clone();
        move || c.close()
    });
}

fn apply(ui: &MainWindow, v: ShareView) {
    ui.set_share_stage(match v.stage {
        Stage::Idle => ShareStage::Idle,
        Stage::SelectingSource => ShareStage::SelectingSource,
        Stage::Preparing => ShareStage::Preparing,
        Stage::Preview => ShareStage::Preview,
        Stage::Live => ShareStage::Live,
        Stage::Paused => ShareStage::Paused,
        Stage::Stopping => ShareStage::Stopping,
        Stage::Error => ShareStage::Error,
    });
    ui.set_share_available(v.available);
    ui.set_share_availability(v.availability.into());
    ui.set_share_audio_available(v.audio_available);
    ui.set_share_audio_reason(v.audio_reason.into());
    ui.set_share_source(v.source.into());
    ui.set_share_audio_status(v.audio_status.into());
    ui.set_share_stats(v.stats.into());
    ui.set_share_viewers(i32::try_from(v.viewers).unwrap_or(i32::MAX));
    ui.set_share_can_pause(v.can_pause);
    ui.set_share_error_title(v.error_title.into());
    ui.set_share_error_text(v.error_text.into());
    if let Some(on) = v.audio_on {
        ui.set_share_audio_on(on);
    }
}
