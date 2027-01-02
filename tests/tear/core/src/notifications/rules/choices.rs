// SPDX-License-Identifier: MIT

use super::{DbusHintCase, NotifAction, RuleSpec};
use kylver_tear_support::composite::Choice;

pub(super) fn all() -> Vec<Choice<NotifAction>> {
    let mut out = config_choices();
    add_evaluations(&mut out);
    add_markup(&mut out);
    add_urls_and_entities(&mut out);
    add_images_and_paths(&mut out);
    add_dbus_hints(&mut out);
    out
}

fn config_choices() -> Vec<Choice<NotifAction>> {
    vec![
        Choice::exact(NotifAction::ToggleDnd),
        Choice::exact(NotifAction::ToggleFullscreen),
        Choice::exact(NotifAction::ToggleQuietOnFullscreen),
        Choice::exact(NotifAction::ToggleCriticalBypass),
        Choice::exact(NotifAction::AddConfigMute("Slack".to_owned())),
        Choice::exact(NotifAction::AddConfigMute(
            "org.mozilla.firefox.desktop".to_owned(),
        )),
        Choice::exact(NotifAction::AddConfigMute("disc*".to_owned())),
        Choice::exact(NotifAction::ClearConfigMute),
        Choice::exact(NotifAction::AddRuntimeMute("firefox".to_owned())),
        Choice::exact(NotifAction::AddRuntimeMute(
            "com.slack.Slack.desktop".to_owned(),
        )),
        Choice::exact(NotifAction::ClearRuntimeMute),
        Choice::exact(NotifAction::PushRule(RuleSpec {
            app_name: Some("fire*".to_owned()),
            desktop_entry: None,
            category: None,
            urgency: None,
            summary_contains: Some("urgent".to_owned()),
            ignore: false,
            mute: false,
            bypass_dnd: true,
            urgency_override: Some(2),
            timeout_ms: Some(0),
        })),
        Choice::exact(NotifAction::PushRule(RuleSpec {
            app_name: None,
            desktop_entry: Some("org.mozilla.firefox.desktop".to_owned()),
            category: Some("im.*".to_owned()),
            urgency: Some(1),
            summary_contains: None,
            ignore: true,
            mute: false,
            bypass_dnd: false,
            urgency_override: None,
            timeout_ms: None,
        })),
        Choice::exact(NotifAction::PushRule(RuleSpec {
            app_name: Some("?lack".to_owned()),
            desktop_entry: None,
            category: None,
            urgency: None,
            summary_contains: None,
            ignore: false,
            mute: true,
            bypass_dnd: false,
            urgency_override: Some(0),
            timeout_ms: Some(2000),
        })),
        Choice::exact(NotifAction::ClearRules),
    ]
}

fn add_evaluations(out: &mut Vec<Choice<NotifAction>>) {
    for (app_name, desktop_entry, category, urgency, summary) in [
        (
            "Firefox",
            Some("org.mozilla.firefox"),
            Some("im.received"),
            1,
            "New message",
        ),
        (
            "Firefox",
            Some("org.mozilla.firefox.desktop"),
            None,
            2,
            "Urgent alert",
        ),
        (
            "Slack",
            Some("com.slack.Slack"),
            Some("im.received"),
            1,
            "Ping",
        ),
        ("Discord", None, None, 0, "Hello"),
        ("System", None, Some("device.error"), 2, "Battery critical"),
    ] {
        out.push(Choice::exact(NotifAction::EvaluateCheck {
            app_name: app_name.to_owned(),
            desktop_entry: desktop_entry.map(str::to_owned),
            category: category.map(str::to_owned),
            urgency,
            summary: summary.to_owned(),
        }));
    }
}

fn add_markup(out: &mut Vec<Choice<NotifAction>>) {
    for (raw_body, app_name, desktop_entry) in [
        (
            "<b>Hello</b> <i>world</i> <a href=\"https://example.com\">click</a>",
            "App",
            None,
        ),
        (
            "<b>nested <b>bold</b></b> <u>under</u> <s>strike</s><br/>line2",
            "App",
            None,
        ),
        (
            "<a href=\"javascript:alert(1)\">click</a> <script>x</script>",
            "App",
            None,
        ),
        (
            "<a href=\"https://good.com\">outer <a href=\"javascript:bad()\">inner</a></a>",
            "App",
            None,
        ),
        (
            "Visit https://example.com/a(b). And http://127.0.0.1:8080/ok!",
            "App",
            None,
        ),
        (
            "https://github.com\n\nPR merged successfully",
            "Firefox",
            Some("org.mozilla.firefox.desktop"),
        ),
        (
            "https://WWW.github.com\nNew issue comment",
            "Chromium",
            None,
        ),
        (
            "<a href=\"https://www.example.org\">example.org</a><br>Body text",
            "Brave",
            None,
        ),
        (
            "&lt;b&gt;not bold&lt;/b&gt; &amp;amp;lt; &#39;ok&#x27;",
            "App",
            None,
        ),
        ("<b>unclosed <i>tags</b></b></b>", "App", None),
        (
            "🎉https://example.com/path🎉 and http://bad..host/",
            "App",
            None,
        ),
    ] {
        out.push(Choice::exact(NotifAction::MarkupCheck {
            raw_body: raw_body.to_owned(),
            app_name: app_name.to_owned(),
            desktop_entry: desktop_entry.map(str::to_owned),
        }));
    }
}

fn add_urls_and_entities(out: &mut Vec<Choice<NotifAction>>) {
    for url in [
        "https://example.com/path?a=1&b=2#frag",
        "http://[::1]:8080/test",
        "mailto:alice@example.com?subject=hi",
        "mailto:alice@foo..bar",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://user:pass@example.com/",
        "https://example.com/a/../b",
        "https://example.com/%2e%2e/secret",
        "http://2130706433/",
        "http://0x7f.0.0.1/",
        "http://0177.0.0.1/",
        "http://127.1/",
        "https://example.com\\evil",
        "https://example.com/\nfoo",
    ] {
        out.push(Choice::exact(NotifAction::UrlCheck(url.to_owned())));
    }

    for ent in [
        "&amp;lt;",
        "&amp;amp;amp;amp;lt;",
        "&#0;&#x00;&#7;&#10;&#9;",
        "café&amp;naïve&unknown;&;",
        "&#999999999;&#x110000;",
    ] {
        out.push(Choice::exact(NotifAction::EntityCheck(ent.to_owned())));
    }
}

fn add_images_and_paths(out: &mut Vec<Choice<NotifAction>>) {
    for (w, h, stride, alpha, bps, ch, len) in [
        (4, 4, 16, true, 8, 4, 64),
        (256, 128, 256 * 3, false, 8, 3, 256 * 128 * 3),
        (200, 100, 200 * 4 + 16, true, 8, 4, 100 * (200 * 4 + 16)),
        (0, 10, 40, true, 8, 4, 400),
        (-1, 10, 40, true, 8, 4, 400),
        (3000, 10, 12000, true, 8, 4, 120000),
        (4, 4, 12, true, 8, 3, 64),
        (4, 4, 16, false, 8, 4, 64),
        (4, 4, 16, true, 16, 4, 64),
        (4, 4, 16, true, 8, 4, 10),
    ] {
        out.push(Choice::exact(NotifAction::ImageDataCheck {
            width: w,
            height: h,
            rowstride: stride,
            has_alpha: alpha,
            bits_per_sample: bps,
            channels: ch,
            data_len: len,
        }));
    }

    for p in [
        "/home/alice/pic.png",
        "/tmp/snap.png",
        "relative/pic.png",
        "/home/alice/../etc/passwd",
        "/proc/self/environ",
        "/sys/class/net",
        "/etc/shadow",
        "/dev/null",
        "/boot/vmlinuz",
        "/root/secret.png",
        "/home/alice/bad\0.png",
        "/home/alice/bad\n.png",
    ] {
        out.push(Choice::exact(NotifAction::PathSafetyCheck(p.to_owned())));
    }
}

fn add_dbus_hints(out: &mut Vec<Choice<NotifAction>>) {
    for case in [
        DbusHintCase::ValidFull,
        DbusHintCase::FallbackImageDataWhenPrimaryInvalid,
        DbusHintCase::FallbackImagePathWhenPrimaryNonString,
        DbusHintCase::HugeFloatValue,
        DbusHintCase::NonFiniteFloatValue,
        DbusHintCase::SyncTagPrecedence,
        DbusHintCase::NestedVariantUrgency,
    ] {
        out.push(Choice::exact(NotifAction::DbusHintsCheck(case)));
    }
}
