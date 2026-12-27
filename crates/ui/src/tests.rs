use ratatui::style::{Color, Modifier};

use crate::testing::{demo_app, find, render, text};

#[test]
fn header_gives_way_logo_first_then_more_actions_then_globals_then_actions() {
    let at = |w: u16| text(&render(&demo_app(w, 24)));
    // The narrowest screen each is still on.
    let until = |what: &str| (37..=200).find(|&w| at(w).contains(what)).expect("shown at 200");
    let widths = ["| |_/ _", "<space>", "<ctrl-k>", "<ctrl-c>", "<d>", "User:"].map(until);
    assert!(widths.is_sorted_by(|a, b| a >= b), "{widths:?}");
    let [logo, third, second, globals, actions, _] = widths;
    assert!(logo > third && third > second && second > globals && globals > actions, "{widths:?}");
    assert!(globals <= 80, "the keys and `?` both fit the smallest terminal: {widths:?}");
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
    assert!(b[(x, y)].modifier.contains(Modifier::BOLD), "values are bold");
    let (x, y) = find(&b, "<1>").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Indexed(170), "namespace keys are magenta");
    let (x, y) = find(&b, "<ctrl-d>").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Indexed(33));
    let (x, y) = find(&b, "Describe").unwrap();
    assert_eq!(b[(x, y)].fg, Color::Reset, "labels use the default fg");
    let b = render(&demo_app(160, 30));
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

mod table {
    use app::Event;
    use app::keys::{Code, Key};
    use ratatui::style::{Color, Modifier};

    use crate::testing::{demo_app, find, render, text};

    fn keys(app: &mut app::App, s: &str) {
        for c in s.chars() {
            app.update(Event::Key(Key::char(c)));
        }
    }

    #[test]
    fn pods_120x30() {
        insta::assert_snapshot!(text(&render(&demo_app(120, 30))));
    }

    #[test]
    fn pods_80x24() {
        insta::assert_snapshot!(text(&render(&demo_app(80, 24))));
    }

    #[test]
    fn filtered_faults_and_sorted_80x24() {
        let mut app = demo_app(80, 24);
        keys(&mut app, "/a");
        app.update(Event::Key(Key::new(Code::Enter)));
        app.update(Event::Key(Key::ctrl('z')));
        keys(&mut app, "SS");
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn title_parts_are_coloured() {
        let b = render(&demo_app(120, 30));
        let (x, y) = find(&b, "Pods(shop)[12]").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(44), "kind aqua");
        assert_eq!(b[(x + 5, y)].fg, Color::Indexed(170), "namespace magenta");
        assert_eq!(b[(x + 10, y)].fg, Color::White, "count white");
        assert!(b[(x + 10, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(b[(0, y)].fg, Color::Indexed(33), "border");
    }

    #[test]
    fn rows_are_coloured_by_health_and_the_cursor_row_fills() {
        let b = render(&demo_app(120, 30));
        let fg = |name: &str| {
            let (x, y) = find(&b, name).unwrap();
            b[(x, y)].fg
        };
        assert_eq!(fg("api-7f9c6d-9mzpt"), Color::Indexed(117));
        assert_eq!(fg("cart-5d8b7c"), Color::Indexed(203));
        assert_eq!(fg("payments-77bd4f"), Color::Indexed(214));
        assert_eq!(fg("migrate-28411"), Color::Indexed(243));
        let (_, y) = find(&b, "api-7f9c6d-2xk4q").unwrap();
        for x in 1..119 {
            assert_eq!(b[(x, y)].bg, Color::Indexed(44), "cursor bg at {x}");
            assert_eq!(b[(x, y)].fg, Color::Black);
        }
        let (_, y2) = find(&b, "api-7f9c6d-9mzpt").unwrap();
        assert_eq!(b[(50, y2)].bg, Color::Reset, "no fill elsewhere");
        let (x, y) = find(&b, "NAME").unwrap();
        assert_eq!(
            (b[(x, y)].fg, b[(x, y)].modifier.contains(Modifier::BOLD)),
            (Color::White, true)
        );
    }

    #[test]
    fn crumbs_and_flash() {
        let mut app = demo_app(80, 24);
        app.update(Event::Key(Key::char('?')));
        let b = render(&app);
        let (x, y) = find(&b, "<pods>").unwrap();
        assert_eq!((y, b[(x, y)].bg), (23, Color::Indexed(44)));
        let (x, y) = find(&b, "<help>").unwrap();
        assert_eq!(b[(x, y)].bg, Color::Indexed(214), "current crumb orange");
        assert_eq!(b[(x, y)].fg, Color::Black);

        let (mut app, fake) = crate::testing::demo_with(80, 24);
        crate::testing::press(&mut app, &fake, &crate::testing::chars(":nope"));
        crate::testing::press(&mut app, &fake, &[Key::new(Code::Enter)]);
        let t = text(&render(&app));
        assert!(
            t.lines().last().unwrap().trim_end().ends_with("no resource named \"nope\""),
            "{t}"
        );
    }

    #[test]
    fn ages_are_drawn_from_the_creation_time_and_the_clock() {
        let mut app = demo_app(120, 30);
        let id = match &app.top_table().unwrap().source {
            app::Source::Kind { watch, .. } => *watch,
            _ => unreachable!(),
        };
        let row = model::table::Row::new(
            "uid-x",
            Some("shop".into()),
            "aaa-young",
            ["aaa-young", "1/1", "Running", "0", "10.0.0.1", "n1", "2d"].map(String::from).to_vec(),
        )
        .with_created(Some(1_000_000));
        app.update(Event::Watch(
            id,
            model::feed::WatchEvent::Changes { upserts: vec![row], deletes: vec![] },
        ));
        app.update(Event::Tick { now: 1_000_330 });
        let t = text(&render(&app));
        let line = t.lines().find(|l| l.contains("aaa-young")).unwrap();
        assert!(line.contains(" 5m30s "), "{line}");
    }

    #[test]
    fn readonly_shows_on_the_crumbs_line() {
        let mut app = demo_app(80, 24);
        app.readonly = true;
        let b = render(&app);
        let (x, y) = find(&b, "readonly").unwrap();
        assert_eq!((y, x + 8), (23, 79));
        assert_eq!(b[(x, y)].fg, Color::Indexed(214));
    }

    #[test]
    fn a_lost_watch_says_reconnecting_and_dims_its_rows() {
        let mut app = demo_app(80, 24);
        app.update(Event::Tick { now: 1_000_100 });
        if let Some(app::View::Table(t)) = app.stack.last_mut() {
            t.stale = Some("connection reset".into());
            t.stale_since = Some(1_000_000);
        }
        let b = render(&app);
        let t = text(&b);
        assert!(t.contains("Pods(shop)[12] ⟳ reconnecting 100s"), "{t}");
        assert!(t.contains("✗ unreachable"), "every watch is lost: {t}");
        let (x, y) = find(&b, "cart-5d8b7c").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(243), "dimmed");
    }

    #[test]
    fn a_refused_watch_says_no_access_with_the_reason_80x24() {
        let mut app = demo_app(80, 24);
        if let Some(app::View::Table(t)) = app.stack.last_mut() {
            t.table.clear();
            t.stale = Some(
                "pods is forbidden: User \"dev\" cannot list resource \"pods\" in API group \"\" in the namespace \"shop\"".into(),
            );
        }
        let t = text(&render(&app));
        assert!(t.contains("Pods(shop)[0] [no access]") && !t.contains("unreachable"), "{t}");
        insta::assert_snapshot!(t);
    }

    #[test]
    fn hidden_columns_get_a_marker_and_name_survives() {
        let t = text(&render(&demo_app(80, 24)));
        let header = t.lines().nth(8).unwrap();
        assert!(header.contains('›'), "{header}");
        assert!(t.contains("checkout-6c4f9b-lw8rd"), "names are not cut at 80 columns");
    }
}

mod prompt {
    use app::Event;
    use app::keys::{Code, Key};
    use ratatui::style::Color;

    use crate::testing::{demo_app, find, render, text};

    fn typed(width: u16, height: u16, s: &str) -> app::App {
        let mut app = demo_app(width, height);
        for c in s.chars() {
            app.update(Event::Key(Key::char(c)));
        }
        app
    }

    #[test]
    fn command_prompt_120x30() {
        insta::assert_snapshot!(text(&render(&typed(120, 30, ":s"))));
    }

    #[test]
    fn command_prompt_80x24() {
        insta::assert_snapshot!(text(&render(&typed(80, 24, ":de"))));
    }

    #[test]
    fn filter_prompt_80x24() {
        insta::assert_snapshot!(text(&render(&typed(80, 24, "/web"))));
    }

    #[test]
    fn ghost_is_dim_and_the_selected_suggestion_uses_the_cursor_colour() {
        let b = render(&typed(120, 30, ":dep"));
        let (x, y) = find(&b, ":dep").unwrap();
        assert_eq!(b[(x + 4, y)].symbol(), "l");
        assert_eq!(b[(x + 4, y)].fg, Color::Indexed(243));
        let (x, y) = find(&b, "deployments  deploy").unwrap();
        assert_eq!(b[(x, y)].bg, Color::Indexed(44));
    }

    #[test]
    fn down_moves_the_selection_and_the_ghost() {
        let mut app = typed(120, 30, ":s");
        app.update(Event::Key(Key::new(Code::Down)));
        let b = render(&app);
        let (x, y) = find(&b, "services      svc").unwrap();
        assert_eq!(b[(x, y)].bg, Color::Indexed(44));
        assert_eq!(app.ghost().as_deref(), Some("ervices"));
    }
}

mod text {
    use app::keys::{Code, Key};
    use ratatui::style::Color;

    use crate::testing::{chars, demo_with, find, press, render, text};

    fn on_web(width: u16, height: u16, key: char) -> app::App {
        let (mut app, fake) = demo_with(width, height);
        press(&mut app, &fake, &chars("/web-5f6d8c-7"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char(key)]);
        app
    }

    #[test]
    fn describe_120x30() {
        insta::assert_snapshot!(text(&render(&on_web(120, 30, 'd'))));
    }

    #[test]
    fn describe_80x24() {
        insta::assert_snapshot!(text(&render(&on_web(80, 24, 'd'))));
    }

    #[test]
    fn yaml_120x30() {
        insta::assert_snapshot!(text(&render(&on_web(120, 30, 'y'))));
    }

    #[test]
    fn yaml_80x24() {
        insta::assert_snapshot!(text(&render(&on_web(80, 24, 'y'))));
    }

    #[test]
    fn help_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars("?"));
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn describe_keys_are_aqua_and_states_coloured() {
        let b = render(&on_web(120, 30, 'd'));
        let (x, y) = find(&b, "Namespace:").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(44));
        let (x, y) = find(&b, "Running").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(117));
        let (x, y) = find(&b, "Namespace:          shop").unwrap();
        assert_eq!(b[(x + 20, y)].fg, Color::White, "values white");
    }

    /// The describe of the pod whose container crashes.
    fn on_cart(width: u16, height: u16) -> (app::App, cluster::fake::FakeCluster) {
        let (mut app, fake) = demo_with(width, height);
        press(&mut app, &fake, &chars("/cart-5d8b7c"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('d')]);
        (app, fake)
    }

    #[test]
    fn describe_in_two_columns_150x30() {
        insta::assert_snapshot!(text(&render(&on_cart(150, 30).0)));
    }

    #[test]
    fn describe_of_a_crash_80x24() {
        let (mut app, fake) = on_cart(80, 24);
        press(&mut app, &fake, &[Key::new(Code::End)]);
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn describe_colours_what_is_wrong() {
        let b = render(&on_cart(150, 30).0);
        let theme = crate::theme::Theme::named("classic").unwrap();
        let fg = |s: &str, skip: u16| {
            let (x, y) = find(&b, s).unwrap();
            b[(x + skip, y)].fg
        };
        assert_eq!(fg("Waiting", 0), theme.error);
        assert_eq!(fg("Exit Code:", 14), theme.error);
        assert_eq!(fg("Restart Count:", 16), theme.warn);
        assert_eq!(fg("STRIPE_KEY", 0), theme.dim);
        assert_eq!(fg("Warning  BackOff", 9), theme.warn);
        assert_eq!(fg("Normal", 0), theme.value);
        assert_eq!(fg("2m (x58", 0), theme.dim);
        assert_eq!(fg("PodScheduled  True", 14), theme.ok);
    }

    #[test]
    fn describe_knows_which_conditions_are_good_when_false() {
        let (mut app, _) = on_cart(150, 30);
        if let Some(app::View::Text(t)) = app.stack.last_mut() {
            t.lines = [
                "Status:             Ready,SchedulingDisabled",
                "Replicas:           1/2 ready, 2 updated",
                "",
                "Conditions:",
                "  Type            Status  Reason",
                "  MemoryPressure  True    Low",
                "  DiskPressure    False   Fine",
                "  Available       False   TooFew",
            ]
            .map(String::from)
            .to_vec();
        }
        let b = render(&app);
        let theme = crate::theme::Theme::named("classic").unwrap();
        let fg = |s: &str, skip: u16| {
            let (x, y) = find(&b, s).unwrap();
            b[(x + skip, y)].fg
        };
        assert_eq!(fg("MemoryPressure", 16), theme.error);
        assert_eq!(fg("DiskPressure", 16), theme.ok);
        assert_eq!(fg("Available  ", 16), theme.error);
        assert_eq!(fg("Ready,Sched", 0), theme.warn);
        assert_eq!(fg("1/2 ready", 0), theme.warn);
    }

    #[test]
    fn a_describe_scrolled_past_a_wider_screen_still_shows() {
        let (mut app, fake) = on_cart(80, 24);
        press(&mut app, &fake, &[Key::new(Code::End)]);
        app.update(app::Event::Resize { width: 160, height: 45 });
        assert!(text(&render(&app)).contains("CrashLoopBackOff"));
    }

    #[test]
    fn text_scrolls_within_its_length() {
        let mut app = on_web(80, 24, 'y');
        if let Some(app::View::Text(t)) = app.stack.last_mut() {
            t.lines = (0..40).map(|i| format!("line{i}: x")).collect();
        }
        let fake = cluster::fake::demo();
        press(&mut app, &fake, &[Key::new(Code::Down), Key::new(Code::Down)]);
        let t = text(&render(&app));
        assert!(t.lines().nth(8).unwrap().contains("line2:"), "{t}");
        press(&mut app, &fake, &[Key::new(Code::End)]);
        let t = text(&render(&app));
        assert!(t.lines().nth(21).unwrap().contains("line39:"), "the last line at the bottom: {t}");
    }
}

mod logs {
    use app::keys::{Code, Key};
    use ratatui::style::Color;

    use crate::testing::{chars, demo_with, find, press, render, text};

    fn logs_of_web(width: u16, height: u16, extra: &str) -> app::App {
        let (mut app, fake) = demo_with(width, height);
        press(&mut app, &fake, &chars("/web-5f6d8c-7"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('l')]);
        press(&mut app, &fake, &chars(extra));
        app
    }

    #[test]
    fn logs_120x30() {
        insta::assert_snapshot!(text(&render(&logs_of_web(120, 30, ""))));
    }

    /// A Rollout's logs, its update on one pod of three.
    fn logs_of_a_canary(width: u16, height: u16, stable: i64, extra: &str) -> app::App {
        let (mut app, fake) = demo_with(width, height);
        let pod = |i: i64, role: &str| model::feed::LogPod {
            uid: format!("uid-{i}"),
            name: format!("checkout-canary-{role}-x7k{i:02}"),
            role: Some(role.into()),
            created: i,
            containers: vec!["app".into()],
            started: vec!["app".into()],
            waiting: None,
        };
        let mut pods: Vec<_> = (0..stable).map(|i| pod(i, "stable")).collect();
        pods.push(pod(99, "canary"));
        for (i, p) in pods.iter().enumerate() {
            let line = |s: usize, text: &str| format!("2026-12-27T10:00:{:02}.5Z {text}", s + i);
            let lines = match p.role.as_deref() {
                Some("canary") => [
                    line(1, "INFO GET /cart 200 in 12 ms"),
                    line(4, "ERROR GET /checkout 500: connect postgres:5432: connection refused"),
                ],
                _ => [
                    line(1, "INFO GET /cart 200 in 11 ms"),
                    line(3, "INFO GET /checkout 200 in 48 ms"),
                ],
            };
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            let _ = fake.clone().with_logs("shop", &p.name, "app", &lines);
        }
        fake.set_log_pods(
            model::feed::ObjectRef {
                kind: "rollouts.argoproj.io".into(),
                namespace: Some("shop".into()),
                name: "checkout-canary".into(),
            },
            pods,
        );
        press(&mut app, &fake, &chars(":ro /checkout-canary"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('l')]);
        press(&mut app, &fake, &chars(extra));
        app
    }

    #[test]
    fn a_canary_80x24() {
        insta::assert_snapshot!(text(&render(&logs_of_a_canary(80, 24, 2, ""))));
    }

    #[test]
    fn a_canary_with_pods_left_out_120x30() {
        insta::assert_snapshot!(text(&render(&logs_of_a_canary(120, 30, 33, "t"))));
    }

    #[test]
    fn a_canary_has_a_colour_of_its_own() {
        let b = render(&logs_of_a_canary(120, 30, 2, ""));
        let colour = |mark: &str| b[find(&b, mark).unwrap()].fg;
        assert_eq!(colour("stable x7k00"), colour("stable x7k01"));
        assert_ne!(colour("stable x7k00"), colour("canary x7k99"));
        let title = text(&render(&logs_of_a_canary(120, 30, 2, "cc")));
        assert!(title.contains("Logs(shop/checkout-canary:canary)[3 pods]"), "{title}");
        assert!(!title.contains("stable x7k00"), "{title}");
    }

    #[test]
    fn logs_with_timestamps_80x24() {
        insta::assert_snapshot!(text(&render(&logs_of_web(80, 24, "t"))));
    }

    #[test]
    fn logs_wrapped_80x24() {
        let mut app = logs_of_web(80, 24, "w");
        if let Some(app::View::Logs(l)) = app.stack.last_mut() {
            l.buffer.push(&format!("2026-12-26T10:07:00Z WARN {}", "long ".repeat(30)));
        }
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn levels_are_coloured_and_timestamps_dim() {
        let b = render(&logs_of_web(120, 30, "t"));
        let (x, y) = find(&b, "ERROR").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(203));
        let (x, y) = find(&b, "WARN").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(214));
        let (x, y) = find(&b, "2026-12-26T10:00:00").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(243));
    }

    #[test]
    fn the_title_names_the_container_and_follow() {
        let t = text(&render(&logs_of_web(120, 30, "")));
        assert!(t.contains(" Logs(shop/web-5f6d8c-7tq9b:web)[follow] "), "{t}");
    }

    #[test]
    fn a_frame_draws_only_the_screen_of_a_full_buffer() {
        let mut app = logs_of_web(80, 24, "");
        if let Some(app::View::Logs(l)) = app.stack.last_mut() {
            for i in 0..model::logs::MAX_LINES {
                l.buffer.push(&format!("2026-12-26T10:07:00Z INFO line {i}"));
            }
        }
        let theme = crate::Theme::default();
        let Some(app::View::Logs(l)) = app.stack.last() else { unreachable!() };
        let lines = crate::logs::lines(l, 14, 78, &theme);
        assert_eq!(lines.len(), 14);
        let last: String = lines[13].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(last.ends_with("line 9999"), "{last}");
    }
}

mod events {
    use app::keys::{Code, Key};

    use crate::testing::{chars, demo_with, press, render, text};

    #[test]
    fn events_about_a_pod_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars("/cart"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('E')]);
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn events_120x30() {
        let (mut app, fake) = demo_with(120, 30);
        press(&mut app, &fake, &chars(":events"));
        press(&mut app, &fake, &[Key::new(Code::Enter)]);
        insta::assert_snapshot!(text(&render(&app)));
    }
}

mod dialog {
    use app::keys::Key;
    use ratatui::style::Color;

    use crate::testing::{chars, demo_with, find, press, render, text};

    #[test]
    fn delete_one_120x30() {
        let (mut app, fake) = demo_with(120, 30);
        press(&mut app, &fake, &[Key::ctrl('d')]);
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn delete_marked_in_production_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        app.info.context = "prod-eu".into();
        press(&mut app, &fake, &chars("       "));
        press(&mut app, &fake, &[Key::ctrl('d')]);
        press(&mut app, &fake, &chars("7"));
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn scale_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars(":deploy"));
        press(&mut app, &fake, &[Key::new(app::keys::Code::Enter), Key::char('s')]);
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn delete_a_context_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars(":ctx"));
        press(&mut app, &fake, &[Key::new(app::keys::Code::Enter)]);
        let eks = "arn:aws:eks:eu-west-1:123456789012:cluster/shop";
        let listed = |name: &str, pair| model::feed::ListedContext { name: name.into(), pair };
        let all = vec![listed("kind-dev", false), listed("old-cluster", false), listed(eks, true)];
        app.update(app::Event::Contexts(Ok(all)));
        press(&mut app, &fake, &chars("G"));
        let removal = model::feed::Removal {
            context: Some("old-cluster".into()),
            cluster: Some("old-cluster".into()),
            user: None,
        };
        app.update(app::Event::ContextRemoval("old-cluster".into(), Ok(removal)));
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn helm_rollback_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars(":helm"));
        let enter = Key::new(app::keys::Code::Enter);
        press(&mut app, &fake, &[enter]);
        press(&mut app, &fake, &[enter]);
        press(&mut app, &fake, &chars("G"));
        press(&mut app, &fake, &[Key::ctrl('l')]);
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn reveal_secret_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars(":secrets"));
        press(&mut app, &fake, &[Key::new(app::keys::Code::Enter)]);
        press(&mut app, &fake, &chars("yx"));
        insta::assert_snapshot!(text(&render(&app)));
    }

    /// The key that shows the values is on screen even at the smallest size.
    #[test]
    fn a_secret_says_how_to_show_its_values() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars(":secrets"));
        press(&mut app, &fake, &[Key::new(app::keys::Code::Enter)]);
        for view in ["d", "y"] {
            press(&mut app, &fake, &chars(view));
            let screen = text(&render(&app));
            assert!(screen.contains("<x>    Reveal"), "{screen}");
            press(&mut app, &fake, &[Key::new(app::keys::Code::Esc)]);
        }
    }

    #[test]
    fn port_forward_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars("/web-5f6d8c-7"));
        press(&mut app, &fake, &[Key::new(app::keys::Code::Enter)]);
        let effects = app.update(app::Event::Key(Key::char('F')));
        let [app::Effect::Ports { id, .. }] = effects.as_slice() else { panic!("{effects:?}") };
        app.update(app::Event::Ports(*id, Ok(vec![80, 9090])));
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn the_dialog_border_is_red_and_the_typed_answer_turns_green() {
        let (mut app, fake) = demo_with(80, 24);
        app.info.context = "prod-eu".into();
        press(&mut app, &fake, &[Key::ctrl('d')]);
        press(&mut app, &fake, &chars("api-7f9c6d-2xk4q"));
        let b = render(&app);
        let (x, y) = find(&b, "─ Delete ─").unwrap();
        assert_eq!(b[(x + 2, y)].fg, Color::Indexed(203));
        let (x, y) = find(&b, "> api-7f9c6d-2xk4q").unwrap();
        assert_eq!(b[(x + 2, y)].fg, Color::Indexed(117));
    }
}

mod pulses {
    use app::keys::{Code, Key};
    use ratatui::style::Color;

    use crate::testing::{chars, demo_with, find, press, render, text};

    fn pulses(width: u16, height: u16) -> app::App {
        let (mut app, fake) = demo_with(width, height);
        press(&mut app, &fake, &chars(":pulses"));
        press(&mut app, &fake, &[Key::new(Code::Enter)]);
        app
    }

    #[test]
    fn pulses_120x30() {
        insta::assert_snapshot!(text(&render(&pulses(120, 30))));
    }

    #[test]
    fn pulses_80x24() {
        insta::assert_snapshot!(text(&render(&pulses(80, 24))));
    }

    #[test]
    fn pulses_80x24_without_metrics_or_access() {
        let (mut app, fake) = demo_with(80, 24);
        app.update(app::Event::Usage(None));
        press(&mut app, &fake, &chars(":pulses"));
        press(&mut app, &fake, &[Key::new(Code::Enter)]);
        let Some(app::View::Pulses(p)) = app.stack.last_mut() else { panic!("pulses") };
        p.tiles[4].view.stale = Some("jobs.batch is forbidden".into());
        p.tiles[5].view.loading = true;
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn a_long_node_name_is_cut_to_fit_80x24() {
        let mut app = pulses(80, 24);
        let share = |node: &str, percent| {
            Some(model::feed::NodeShare { node: format!("{node}.eu-west-1.internal"), percent })
        };
        app.usage = Some(model::feed::Usage {
            cpu: 42,
            mem: 54,
            busiest_cpu: share("gke-shop-default-pool-7d9f8b6c-x2k4", 90),
            busiest_mem: share("ip-10-0-12-34", 100),
        });
        let screen = text(&render(&app));
        let line = screen.lines().find(|l| l.contains("busiest")).unwrap();
        assert!(line.contains("90%") && line.contains("MEM ip-10-0-12-34 100%"), "{line}");
    }

    #[test]
    fn bar_segments_are_coloured_by_health() {
        let b = render(&pulses(120, 30));
        let (x, y) = find(&b, "Pods").unwrap();
        let row: Vec<_> =
            (x..x + 40).map(|i| (b[(i, y)].symbol().to_string(), b[(i, y)].fg)).collect();
        let bar: Vec<_> = row.iter().filter(|(s, _)| s == "▇").map(|(_, c)| *c).collect();
        assert_eq!(bar.len(), 6);
        assert_eq!(bar[0], Color::Indexed(117));
        assert!(bar.contains(&Color::Indexed(214)) && bar.contains(&Color::Indexed(203)));
        assert_eq!(*bar.last().unwrap(), Color::Indexed(243));
        let (x, y) = find(&b, "✗4").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(203));
    }
}

mod scroll {
    use app::keys::{Code, Key};

    use crate::testing::{demo_with, press, render, text};

    #[test]
    fn right_scrolls_hidden_columns_into_sight_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(
            &mut app,
            &fake,
            &[Key::new(Code::Right), Key::new(Code::Right), Key::new(Code::Right)],
        );
        let t = text(&render(&app));
        let header = t.lines().nth(8).unwrap();
        assert!(header.starts_with("│‹NAME"), "{header}");
        assert!(
            header.contains("IP") && header.contains("NODE") && header.contains("AGE"),
            "{header}"
        );
        assert!(!header.contains("READY"), "{header}");
        insta::assert_snapshot!(t);
    }
}

mod chrome {
    use app::keys::{Code, Key};

    use crate::testing::{chars, demo_with, press, render, text};

    #[test]
    fn fullscreen_describe_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars("/web-5f6d8c-7"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('d'), Key::char('F')]);
        let t = text(&render(&app));
        assert!(!t.contains("Context:") && !t.contains("<pods>"), "{t}");
        insta::assert_snapshot!(t);
        press(&mut app, &fake, &[Key::new(Code::Esc)]);
        assert_eq!(app.crumbs(), ["pods", "describe"], "esc left fullscreen, not the view");
    }

    #[test]
    fn compact_pods_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &[Key::ctrl('e')]);
        let t = text(&render(&app));
        assert!(!t.contains("Context:") && t.contains("<pods>"), "{t}");
        insta::assert_snapshot!(t);
    }
}

mod logs_filter {
    use app::keys::{Code, Key};

    use crate::testing::{chars, demo_with, press, render, text};

    #[test]
    fn warnings_and_errors_only_80x24() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars("/web-5f6d8c-7"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('l'), Key::char('!')]);
        let t = text(&render(&app));
        assert!(
            t.contains("<!>") && t.contains("WARN slow") && !t.contains("INFO starting"),
            "{t}"
        );
        insta::assert_snapshot!(t);
    }
}

mod logs_json {
    use app::keys::{Code, Key};
    use ratatui::style::Color;

    use crate::testing::{chars, demo_with, find, press, render, text};

    #[test]
    fn json_lines_pretty_print_with_their_level_coloured() {
        let (mut app, fake) = demo_with(80, 24);
        press(&mut app, &fake, &chars("/web-5f6d8c-7"));
        press(&mut app, &fake, &[Key::new(Code::Enter), Key::char('l'), Key::char('J')]);
        if let Some(app::View::Logs(l)) = app.stack.last_mut() {
            l.buffer
                .push(r#"2026-12-26T10:07:00Z {"level":"warn","msg":"slow upstream","ms":1200}"#);
        }
        let b = render(&app);
        let t = text(&b);
        assert!(t.contains("[json]") && t.contains("WARN slow upstream ms=1200"), "{t}");
        let (x, y) = find(&b, "WARN slow upstream").unwrap();
        assert_eq!(b[(x, y)].fg, Color::Indexed(214));
    }
}

/// The keys the header names against what the keys do, for every kind.
mod keys {
    use app::keys::{Code, Key};
    use app::{App, Effect, Event};
    use cluster::fake;
    use model::feed::WatchEvent;
    use model::kinds::KindInfo;
    use model::table::Row;

    use crate::testing::{chars, demo_with, render, text};

    /// Letters and controls that act on a row, not those that move or sort.
    const PLAIN: &str = "abcdefhilmnopqrstuvwxyzDEFJRX";
    const CTRL: &str = "adhklnoprtuwxy";

    fn kinds() -> Vec<KindInfo> {
        let mut kinds = fake::builtin_kinds();
        let like = kinds.iter().find(|k| k.plural == "configmaps").unwrap().clone();
        for (group, kind, plural, namespaced, scale) in [
            ("apps", "DaemonSet", "daemonsets", true, false),
            ("apps", "ReplicaSet", "replicasets", true, true),
            ("", "ServiceAccount", "serviceaccounts", true, false),
            ("", "PersistentVolume", "persistentvolumes", false, false),
            ("networking.k8s.io", "Ingress", "ingresses", true, false),
            ("rbac.authorization.k8s.io", "ClusterRole", "clusterroles", false, false),
            (
                "apiextensions.k8s.io",
                "CustomResourceDefinition",
                "customresourcedefinitions",
                false,
                false,
            ),
            ("monitoring.coreos.com", "Prometheus", "prometheuses", true, true),
            // A CRD that shares a built-in's name has none of its keys.
            ("example.com", "Node", "nodes", true, false),
            ("example.com", "Service", "services", true, false),
        ] {
            kinds.push(KindInfo {
                group: group.into(),
                kind: kind.into(),
                plural: plural.into(),
                short_names: vec![],
                namespaced,
                subresources: if scale { vec!["scale".into()] } else { vec![] },
                ..like.clone()
            });
        }
        kinds
    }

    /// The kind's table with one row, which has an owner.
    fn open(kind: &KindInfo, readonly: bool, width: u16, height: u16) -> App {
        let (mut app, _) = demo_with(width, height);
        app.readonly = readonly;
        app.update(Event::Discovered(Ok(kinds())));
        for key in chars(&format!(":{}", kind.qualified())) {
            app.update(Event::Key(key));
        }
        let effects = app.update(Event::Key(Key::new(Code::Enter)));
        let watch = effects.iter().find_map(|e| match e {
            Effect::Watch { id, .. } => Some(*id),
            _ => None,
        });
        let id = watch.unwrap_or_else(|| panic!("{} opens no watch", kind.qualified()));
        app.update(Event::Watch(id, WatchEvent::Columns(vec!["NAME".into()])));
        let name =
            if kind.plural == "customresourcedefinitions" { "nodes.example.com" } else { "one" };
        let namespace = kind.namespaced.then(|| "shop".into());
        let mut row = Row::new("uid-1", namespace, name, vec![name.into()]);
        row.owner = Some(("Deployment".into(), "web".into()));
        app.update(Event::Watch(id, WatchEvent::Replace(vec![row])));
        app
    }

    fn acts(kind: &KindInfo, readonly: bool, key: Key) -> bool {
        let mut app = open(kind, readonly, 120, 30);
        let depth = app.stack.len();
        let effects = app.update(Event::Key(key));
        !effects.is_empty()
            || app.dialog.is_some()
            || app.stack.len() != depth
            || app.top_table().is_some_and(|t| t.table.marked().next().is_some())
    }

    #[test]
    fn every_kind_names_the_keys_that_act_on_it_and_no_other() {
        for (kind, readonly) in kinds().iter().flat_map(|k| [(k, false), (k, true)]) {
            let what = format!("{}, read-only {readonly}", kind.qualified());
            let hints = open(kind, readonly, 120, 30).view_hints();
            let mut named: Vec<String> = hints.iter().map(|(k, _)| k.to_string()).collect();
            let mut act: Vec<String> = PLAIN
                .chars()
                .filter(|&c| c != 'q' && acts(kind, readonly, Key::char(c)))
                .map(|c| if c == 'F' { "shift-f".into() } else { c.to_string() })
                .collect();
            let ctrl = CTRL.chars().filter(|&c| acts(kind, readonly, Key::ctrl(c)));
            act.extend(ctrl.map(|c| format!("ctrl-{c}")));
            for (name, key) in [("enter", Key::new(Code::Enter)), ("space", Key::char(' '))] {
                if acts(kind, readonly, key) {
                    act.push(name.into());
                }
            }
            named.sort();
            act.sort();
            assert_eq!(named, act, "{what}: named, then what acts");

            // All on screen where there is room, and all in `?` where not.
            let wide = text(&render(&open(kind, readonly, 160, 40)));
            let mut app = open(kind, readonly, 80, 24);
            app.update(Event::Key(Key::char('?')));
            let Some(app::View::Text(help)) = app.top() else { panic!("help") };
            for (key, label) in &hints {
                assert!(wide.contains(&format!("<{key}>")), "{what}: {key} at 160\n{wide}");
                let line = format!("  {key:<14} {label}");
                assert!(help.lines.contains(&line), "{what}: {key} in ?");
            }
        }
    }

    #[test]
    fn the_digits_show_only_where_they_do_something() {
        let kinds = kinds();
        let digits = |plural: &str| {
            let kind = kinds.iter().find(|k| k.plural == plural).unwrap();
            !open(kind, false, 120, 30).digit_hints().is_empty()
        };
        assert!(digits("pods") && digits("ingresses"));
        assert!(!digits("persistentvolumes") && !digits("clusterroles"));
        let kind = kinds.iter().find(|k| k.plural == "secrets").unwrap();
        let mut app = open(kind, false, 120, 30);
        app.update(Event::Key(Key::char('d')));
        assert!(app.digit_hints().is_empty(), "a describe has no namespaces to switch");
        assert!(!text(&render(&app)).contains("<ctrl-z>"), "nor faults to filter");
    }
}

/// Every text shows its long lines in full, wrapped, and scrolls to the end.
mod wrapped {
    use app::keys::{Code, Key};
    use app::{App, Effect, Event};

    use crate::testing::{chars, demo_with, press, render, text};

    const MESSAGE: &str = "MountVolume.SetUp failed for volume \"kube-api-access-jxdj7\" : failed \
                           to sync configmap cache: timed out waiting for the condition";

    /// The explain of a pod, with these lines.
    fn explain(width: u16, height: u16, lines: &str) -> App {
        let (mut app, _) = demo_with(width, height);
        let effects = app.update(Event::Key(Key::char('X')));
        let [Effect::Explain { id, .. }] = effects.as_slice() else { panic!("{effects:?}") };
        app.update(Event::Text(*id, Ok(lines.into())));
        app
    }

    #[test]
    fn explain_80x24() {
        let app = explain(
            80,
            24,
            &format!(
                "explain pod/web-1 · 1 finding\nPod/web-1 is Running on node kind-worker, 1/1 ready\n\n\
                 Containers (1)\n  ✗ container web is crash-looping: the last run was killed by its \
                 liveness probe after 30 s\n      last output: a line of output long enough to need \
                 a second row of the screen\n\nRecent evidence (warning events, last hour, UTC)\n  \
                 11:29:11  FailedMount  pod/web-1  {MESSAGE}"
            ),
        );
        insta::assert_snapshot!(text(&render(&app)));
    }

    #[test]
    fn the_last_words_of_the_last_line_can_be_reached() {
        let lines: Vec<String> = (0..30).map(|i| format!("  {i:02}  {MESSAGE}")).collect();
        let mut app = explain(80, 24, &format!("{}\n  the very end", lines.join("\n")));
        assert!(!text(&render(&app)).contains("the very end"));
        app.update(Event::Key(Key::new(Code::End)));
        let screen = text(&render(&app));
        assert!(screen.contains("the very end") && screen.contains("condition"), "{screen}");
        app.update(Event::Key(Key::new(Code::Up)));
        assert!(!text(&render(&app)).contains("the very end"), "one row up, not lost past the end");
    }

    #[test]
    fn yaml_wraps_and_a_search_does_too() {
        let (mut app, fake) = demo_with(80, 24);
        let effects = app.update(Event::Key(Key::char('y')));
        let [Effect::Yaml { id, .. }] = effects.as_slice() else { panic!("{effects:?}") };
        app.update(Event::Text(*id, Ok(format!("kind: Event\nmessage: {MESSAGE}\nreason: x"))));
        assert!(text(&render(&app)).contains("condition"));
        press(&mut app, &fake, &chars("/message"));
        let screen = text(&render(&app));
        assert!(screen.contains("condition") && !screen.contains("reason: x"), "{screen}");
    }
}
