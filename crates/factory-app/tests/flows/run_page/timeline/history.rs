use super::*;
use factory_workflows::run_description::Description;

fn past(current: &WorkflowRunViewData, n: u32) -> WorkflowRunViewData {
    let mut r = fixture(n);
    r.steps.clear();
    let mut add = |mut s: RunStepDetail, ms: i64| {
        let i = r.steps.len();
        let id = format!("work-{n}-{i}");
        s.number = i + 1;
        s.status = RunStepStatus::Running;
        r.steps.push(s);
        let at = i as i64 * 600_000;
        begin(&mut r, i, &id, at);
        finish(&mut r, i, &id, at + ms, RunStepStatus::Done);
    };
    add(current.steps[1].clone(), i64::from(n - 1) * 60_000);
    let d = Description::from_view(current);
    for (i, next) in d
        .upcoming
        .steps
        .iter()
        .filter(|n| n.src != "bruk.fail")
        .take(3)
        .enumerate()
    {
        let ms = match i {
            0 => 180_000,
            2 if n < 6 => 25_000,
            _ => continue,
        };
        add(
            RunStepDetail {
                title: next.title.clone(),
                node_path: next.path.clone(),
                step_kind: next.step_kind.clone().unwrap(),
                ..Default::default()
            },
            ms,
        );
    }
    r
}
fn upcoming(app: &App, title: &str) -> String {
    (0..5)
        .map(|i| format!("id:rp-upcoming >> nth={i}"))
        .find(|id| {
            app.screen()
                .accessibility(Some(id))
                .unwrap()
                .unwrap()
                .name
                .contains(title)
        })
        .unwrap()
}
fn rows(app: &App, n: usize) -> String {
    app.screen()
        .accessibility(Some(&format!("id:rp-history-cell >> nth={n}")))
        .unwrap()
        .unwrap()
        .name
}

#[test]
fn ranges_align_with_their_boxes_and_follow_the_selection_and_history() {
    let current = upcoming_fix();
    let dir = setup(current.clone());
    let db = ProjectDatabase::open(dir.path().join("factory.db")).unwrap();
    for n in 3..=6 {
        save(&db, past(&current, n));
    }
    let mut app = start(&dir);
    assert!(!app.screen().matches("id:rp-inspector-history").unwrap());
    show(&mut app);
    app.wait_for("id:rp-history").unwrap();
    app.wait_for("text:In past runs · 2 to 5 min from 4 runs")
        .unwrap();
    let names = Description::from_view(&current)
        .upcoming
        .steps
        .into_iter()
        .filter(|n| n.src != "bruk.fail")
        .map(|n| n.title)
        .collect::<Vec<_>>();
    assert_eq!(app.screen().count("id:rp-history-cell").unwrap(), 2);
    for (cell, slot, range) in [
        (0, 0, "About 3 min · 4 runs"),
        (1, 2, "Under 1 min · 3 runs"),
    ] {
        let name = rows(&app, cell);
        assert!(
            name.contains(&format!("{} in past runs · {range}", names[slot])),
            "{name}"
        );
        let geometry = Layout::of(app.screen());
        let measured = geometry.edges(&format!("id:rp-history-cell >> nth={cell}"));
        let job = geometry.edges(&upcoming(&app, &names[slot]));
        assert!(measured.top > job.bottom);
        assert!(
            (measured.left + 4. - job.left).abs() <= 1.,
            "{} vs {}",
            measured.left,
            job.left
        );
    }
    app.press(&upcoming(&app, &names[1])).unwrap();
    assert!(!app.screen().matches("id:rp-inspector-history").unwrap());
    app.press(&upcoming(&app, &names[2])).unwrap();
    app.wait_for("text:In past runs · Under 1 min from 3 runs")
        .unwrap();
    for key in ["mod+1", "mod+2"] {
        app.press_key(key).unwrap();
        for id in ["rp-inspector-history", "rp-history", "rp-history-note"] {
            assert!(!app.screen().matches(&format!("id:{id}")).unwrap());
        }
    }
    show(&mut app);
    app.wait_for("text:In past runs · Under 1 min from 3 runs")
        .unwrap();
    resize_window_holding(&mut app, "id:rp-page", Size::new(px(485.), px(950.)));
    let wrapped = "id:rp-history-cell >> nth=1";
    Layout::of(app.screen()).assert_within_sides(wrapped, "id:rp-timeline-scroll");
    app.wait_for(&format!("{wrapped} >> text:{}", names[2]))
        .unwrap();
    app.press_key("alt+mod+d").unwrap();
    app.wait_for("text:About 3 min · 3 runs").unwrap();
    assert_eq!(app.screen().count("id:rp-history-cell").unwrap(), 1);
    assert!(!app.screen().matches("id:rp-inspector-history").unwrap());
}

#[test]
fn demo_uses_its_own_finished_runs_without_reaching_into_the_open_database() {
    let current = upcoming_fix();
    let dir = setup(current.clone());
    let path = dir.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    for n in 3..=7 {
        save(&db, past(&current, n));
    }
    let mut demo = vec![record(current.clone())];
    for n in 3..=5 {
        demo.push(record(past(&current, n)));
    }
    let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner);
        nav::others::simulate(demo.clone());
        store::open_workflow_run_by_id("run-1");
    });
    show(&mut app);
    app.wait_for("text:In past runs · 2 to 4 min from 3 runs")
        .unwrap();
    assert!(rows(&app, 0).contains("About 3 min · 3 runs"));
}
