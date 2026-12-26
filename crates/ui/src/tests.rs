use ratatui::style::{Color, Modifier};

use crate::testing::{demo_app, find, render, text};

#[test]
fn header_120x30() {
    insta::assert_snapshot!(text(&render(&demo_app(120, 30))));
}

#[test]
fn header_80x24() {
    insta::assert_snapshot!(text(&render(&demo_app(80, 24))));
}

#[test]
fn header_gives_way_logo_first_then_globals_then_actions() {
    // Demo widths: context 21, namespaces 17, actions 18, globals 18, logo 25.
    let at = |w: u16| text(&render(&demo_app(w, 24)));
    let all = at(99);
    assert!(all.contains("| |_/ _") && all.contains("<ctrl-c>") && all.contains("<space>"));
    let no_logo = at(98);
    assert!(!no_logo.contains("| |_/ _") && no_logo.contains("<ctrl-c>"));
    let no_globals = at(73);
    assert!(!no_globals.contains("<ctrl-c>") && no_globals.contains("<space>"));
    let no_actions = at(55);
    assert!(!no_actions.contains("<space>") && no_actions.contains("User:"));
    let tiny = at(37);
    assert!(!tiny.contains("User:") && !tiny.contains("CPU:"));
    assert!(tiny.contains("Context:") && tiny.contains("K8s Rev:") && tiny.contains("<0> all"));
}

#[test]
fn at_80_columns_the_context_and_namespace_keys_show_with_long_values() {
    let mut app = demo_app(80, 24);
    app.info.context = "arn:aws:eks:eu-west-1:123456789012:cluster/prod-eu".into();
    app.info.cluster = app.info.context.clone();
    let t = text(&render(&app));
    assert!(t.contains(" Context:  arn:aws:eks:eu-west-1:1…"), "{t}");
    assert!(t.contains("<5> jobs"), "{t}");
}

#[test]
fn header_colours() {
    let b = render(&demo_app(120, 30));
    let (x, y) = find(&b, "Context:").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Indexed(214), "labels are orange");
    let (x, y) = find(&b, "kind-dev").unwrap();
    assert_eq!(b[(x, y)].fg, Color::White);
    assert!(
        b[(x, y)].modifier.contains(Modifier::BOLD),
        "values are bold"
    );
    let (x, y) = find(&b, "<1>").unwrap();
    assert_eq!(
        b[(x, y)].fg,
        Color::Indexed(170),
        "namespace keys are magenta"
    );
    let (x, y) = find(&b, "<space>").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Indexed(33));
    let (x, y) = find(&b, "Describe").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Reset, "labels use the default fg");
    let (x, y) = find(&b, "| |_/").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Indexed(214));
    assert_eq!(b[(0, 0)].bg, Color::Reset, "no background fill");
}

#[test]
fn cpu_and_mem_say_na_without_metrics() {
    let mut app = demo_app(120, 30);
    app.usage = None;
    let t = text(&render(&app));
    assert!(t.lines().nth(5).unwrap().contains("CPU:      n/a"));
}
