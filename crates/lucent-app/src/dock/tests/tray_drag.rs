use super::*;
use lucent_core::win32::tray_icons::Action as TrayAction;

const ID: &str = "tray-item:chat|notify-7";

fn tray_dock(position: &str, lang: Lang) -> (Dock, (f32, f32), (f32, f32)) {
    let mut d = dock(lang);
    d.apply_settings(Settings { position: position.into(), ..d.settings.clone() }, lang);
    d.set_window(if d.side() { SIDE_ACROSS } else { 1920.0 }, 960.0);
    d.set_layout(["apps", "hidden-tray"].map(|widget| Item { instance: widget.into(), widget: widget.into(), span: Span::Auto }).into());
    d.widgets.data.apply("tray", serde_json::json!([
        {"id":"self","isSelf":true},
        {"id":"notify-7","name":"Chat","exe":"C:\\Chat.exe","hasMenu":true},
        {"id":"notify-8","name":"Chat status","exe":"C:\\Chat.exe"}
    ]));
    d.widgets.open_widget("hidden-tray");
    for _ in 0..5 { d.frame(1.0, &mut Fixed, 1.0); }
    let frame = d.frame(1.0, &mut Fixed, 1.0);
    let glyph = widgets::ui::glyph::LAYERS.to_string();
    let icon = frame.texts.iter().find(|t| t.text == glyph).expect("real flyout cell");
    let [w, h] = Fixed.measure(&icon.text, icon.style);
    let start = (icon.x + w / 2.0, icon.y + h / 2.0);
    let a = d.icon_rect("a").unwrap();
    let b = d.icon_rect("b").unwrap();
    let gap = ((a[0] + b[0] + a[2]) / 2.0, (a[1] + b[1] + a[3]) / 2.0);
    (d, start, gap)
}

#[test]
fn tray_drag_inserts_between_apps_on_each_edge_in_both_reading_directions() {
    for lang in [Lang::En, Lang::Ar] {
        for position in ["bottom", "top", "left", "right"] {
            let (mut d, start, gap) = tray_dock(position, lang);
            d.pointer_down(Button::Left, start, None);
            assert!(d.holds_pointer(), "{position} {lang:?}");
            d.pointer_move(gap);
            assert_eq!(d.pin_slot, Some(1), "{position} {lang:?}");
            let frame = d.frame(1.0, &mut Fixed, 1.0);
            assert!(d.pin_marker().is_some());
            assert!(frame.texts.iter().any(|t| t.text == i18n::ui(lang, "tray.dropPin")));
            assert!(frame.texts.iter().any(|t| t.text == "Esc"));
            assert!(frame.texts.iter().any(|t| t.text == widgets::ui::glyph::CHECK.to_string()));
            assert!(!frame.acts.iter().any(|a| matches!(a, Act::Tray(..))));
            let Some(Command::TrayOrder { order, compact }) = d.pointer_up(Button::Left, gap, &mut Fixed, 1.0) else { panic!("no drop at {position} {lang:?}") };
            assert_eq!(compact, "chat");
            assert_eq!(order, ["a", ID]);
            assert!(!d.holds_pointer() && d.pin_marker().is_none());
        }
    }
}

#[test]
fn tray_drag_cancel_hint_stays_visible_at_window_edges_and_clears_on_escape() {
    for position in ["bottom", "top", "left", "right"] {
        let (mut d, start, gap) = tray_dock(position, Lang::De);
        let cancel = i18n::ui(Lang::De, "tray.dropCancel");
        assert_eq!(cancel, "Loslassen zum Abbrechen");
        d.pointer_down(Button::Left, start, None);
        assert!(!d.tray_dragging());
        d.pointer_move(gap);
        assert!(d.pin_slot.is_some());
        for pos in [(-80.0, -80.0), (d.screen.0 + 120.0, d.screen.1 + 100.0)] {
            d.pointer_move(pos);
            let scale = 1.5;
            let frame = d.frame(1.0, &mut Fixed, scale);
            assert!(d.pin_marker().is_none());
            assert!(!frame.texts.iter().any(|t| t.text == "Esc"));
            for label in [cancel, i18n::ui(Lang::De, "tray.dragToPin"), &widgets::ui::glyph::CLOSE.to_string()] {
                let t = frame.texts.iter().find(|t| t.text == label).expect("cancel cue");
                let [w, h] = Fixed.measure(&t.text, t.style);
                assert!(t.x >= 0.0 && t.x + w <= d.screen.0 * scale, "{position} {label}");
                assert!(t.y >= 0.0 && t.y + h <= d.screen.1 * scale, "{position} {label}");
            }
        }
        assert!(d.dismiss());
        assert!(!d.frame(1.0, &mut Fixed, 1.0).texts.iter().any(|t| t.text == cancel));
    }
}

#[test]
fn tray_click_opens_once_and_cancelled_drags_never_launch() {
    let (mut d, start, gap) = tray_dock("bottom", Lang::En);
    click(&mut d, Button::Left, start);
    let frame = d.frame(1.0, &mut Fixed, 1.0);
    assert!(matches!(frame.acts.as_slice(), [Act::Tray(id, TrayAction::Click)] if id == "notify-7"));
    for cancel in [false, true] {
        let (mut d, start, _) = tray_dock("bottom", Lang::En);
        d.pointer_down(Button::Left, start, None);
        d.pointer_move(gap);
        let release = if cancel { assert!(d.dismiss()); gap } else { (-10.0, -10.0) };
        assert_eq!(d.pointer_up(Button::Left, release, &mut Fixed, 1.0), None);
        assert!(d.pin_slot.is_none() && d.settings.app_order.is_empty() && !d.holds_pointer());
        assert!(!d.frame(1.0, &mut Fixed, 1.0).acts.iter().any(|a| matches!(a, Act::Tray(..))));
    }
}

#[test]
fn tray_pin_tracks_live_icon_reorders_and_unpins_without_becoming_a_launcher() {
    let (mut d, start, gap) = tray_dock("bottom", Lang::En);
    d.settings.app_order = vec![ID.into(), "a".into(), "b".into(), "c".into()];
    d.pointer_down(Button::Left, start, None);
    let Some(Command::TrayOrder { order, .. }) = d.pointer_up(Button::Left, gap, &mut Fixed, 1.0) else { panic!("quick drop") };
    assert_eq!(order, ["a", ID, "b", "c"]);
    d.settings.app_order = order;
    let mut list = d.apps.clone();
    let data = &mut d.widgets.data;
    let active = data.get("tray").clone();
    data.apply("tray:icon:c:\\chat.exe", serde_json::json!("new-picture"));
    assert!(tray_pins::affects_strip("tray:icon:c:\\chat.exe", &d.settings.app_order, data));
    assert!(!tray_pins::affects_strip("tray:icon:c:\\other.exe", &d.settings.app_order, data));
    tray_pins::sync(&mut list, &d.settings.app_order, data);
    assert_eq!(list.len(), 4);
    data.apply("tray", serde_json::json!([]));
    tray_pins::sync(&mut list, &d.settings.app_order, data);
    assert_eq!(list.len(), 3);
    // Windows gave the icon another id (an update of the app): its pin still finds it.
    data.apply("tray", serde_json::json!([{"id":"notify-99","name":"Chat","exe":"C:\\Chat.exe"}]));
    tray_pins::sync(&mut list, &d.settings.app_order, data);
    assert_eq!(list.len(), 4);
    data.apply("tray", active);
    tray_pins::sync(&mut list, &d.settings.app_order, data);
    d.set_apps(list);
    for _ in 0..6 { d.frame(1.0, &mut Fixed, 1.0); }
    let pin = &d.apps[1];
    assert_eq!((&*pin.id, &*pin.icon_key), (ID, "new-picture"));
    assert!(pin.launch_path.is_none() && pin.pinned_path.is_none() && pin.windows.is_empty());
    let p = centre(&d, ID);
    click(&mut d, Button::Left, p);
    click(&mut d, Button::Left, p);
    assert!(matches!(d.pending_acts.as_slice(), [Act::Tray(a, TrayAction::Click), Act::Tray(b, TrayAction::DoubleClick)] if a == "notify-7" && a == b));
    click(&mut d, Button::Right, p);
    let menu = d.menu.as_ref().unwrap();
    assert!(menu.entries.iter().any(|e| e.action == Action::AppMenu));
    let row = menu.rows[menu.entries.iter().position(|e| e.action == Action::Unpin).unwrap()];
    let Some(Command::TrayOrder { order, .. }) = click(&mut d, Button::Left, (row[0]+8.0, row[1]+8.0)) else { panic!("unpin") };
    assert_eq!(order, ["a", "b", "c"]);
}

#[test]
fn moving_a_tray_item_like_an_app_preserves_inactive_pins() {
    let (mut d, _, _) = tray_dock("bottom", Lang::En);
    d.widgets.close();
    d.settings.app_order = vec![ID.into(), "a".into(), "tray-item:other|offline".into(), "b".into(), "c".into()];
    let mut list = d.apps.clone();
    tray_pins::sync(&mut list, &d.settings.app_order, &d.widgets.data);
    d.set_apps(list);
    for _ in 0..5 { d.frame(1.0, &mut Fixed, 1.0); }
    let start = centre(&d, ID);
    let b = centre(&d, "b");
    let end = (b.0 + 16.0, b.1);
    d.pointer_down(Button::Left, start, None);
    d.pointer_move(end);
    let Some(Command::SaveOrder(order)) = d.pointer_up(Button::Left, end, &mut Fixed, 1.0) else { panic!("reorder") };
    assert_eq!(order, ["a", "b", "tray-item:other|offline", ID, "c"]);
    assert!(d.pending_acts.is_empty());
}

#[test]
fn a_tray_item_removed_while_dragging_cannot_pin_the_next_item() {
    let (mut d, start, gap) = tray_dock("bottom", Lang::En);
    d.pointer_down(Button::Left, start, None);
    d.pointer_move(gap);
    d.widgets.data.apply("tray", serde_json::json!([{"id":"other","name":"Other"}]));
    assert_eq!(d.pointer_up(Button::Left, gap, &mut Fixed, 1.0), None);
    assert!(!d.holds_pointer() && d.pin_slot.is_none() && d.pending_acts.is_empty());
}

#[test]
fn tray_order_survives_settings_reload_and_never_appears_in_start() {
    let (mut d, _, _) = tray_dock("bottom", Lang::En);
    d.settings.app_order = vec![ID.into(), "tray-item:chat|notify-8".into(), "a".into()];
    let (saved, _) = Settings::parse(&serde_json::to_string(&d.settings).unwrap());
    assert_eq!(saved.app_order, d.settings.app_order);
    let mut list = d.apps.clone();
    tray_pins::sync(&mut list, &saved.app_order, &d.widgets.data);
    tray_pins::sync(&mut list, &saved.app_order, &d.widgets.data);
    d.set_apps(list);
    assert_eq!(d.apps.iter().map(|app| app.id.as_str()).collect::<Vec<_>>(), [ID, "tray-item:chat|notify-8", "a", "b", "c"]);
    assert_eq!(d.start_pin_values().len(), 3);
}
