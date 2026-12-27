//! 設定とダイアログ（段階 5 の D）のテスト。

use super::*;

/// 公開した状態で決めた接続、エフォート、アイコンが、コアで決めた物と同じか。
fn chooses_like_core(app: &mut TanacodeApp) {
    app.update_public();
    let public = app.snapshot();
    let core = &app.core;
    let id = |profile: &ConnectionProfile| profile.id.clone();
    assert_eq!(
        public.default_connection().map(id),
        core.default_connection().map(id)
    );
    for kind in [ProviderKind::Claude, ProviderKind::Gemini] {
        assert_eq!(public.default_effort(kind), core.default_effort(kind));
    }
    for (index, agent) in public.agents.iter().enumerate() {
        let shown = public
            .agent_connection(agent)
            .map(|(profile, model)| (profile.id.clone(), model.to_owned()));
        let used = core
            .agent_connection(index)
            .map(|(profile, model)| (profile.id, model));
        assert_eq!(shown, used);
        let member = Member::Agent(agent.key.clone());
        assert_eq!(public.avatar_of(&member), core.avatar_of(&member));
    }
    for member in [Member::User, Member::Agent("居ない".to_owned())] {
        assert_eq!(public.avatar_of(&member), core.avatar_of(&member));
    }
}

#[test]
fn 公開した状態でも_使う接続とエフォートとアイコンはコアと同じに決まる() {
    let (mut app, _, _dir) = app();
    chooses_like_core(&mut app);
    let first = app.core.settings.connections[0].clone();
    app.core.settings.connections.push(ConnectionProfile {
        id: "claude".to_owned(),
        kind: ProviderKind::Claude,
        ..first
    });
    app.core.model = " example-model ".to_owned();
    app.core.settings.effort = Some("xhigh".to_owned());
    app.core.settings.user_icon = Some("template:2".to_owned());
    app.core.agents[1].connection = Some(("claude".to_owned(), "opus".to_owned()));
    // 選んでいないときの既定（同梱のアイコン）とは一致しない、画像のアイコン。
    let face = Avatar::Image("face.png".to_owned());
    app.core.agents[1].icon = Some(face.clone());
    chooses_like_core(&mut app);
    let public = app.snapshot();
    let (profile, model) = public.agent_connection(&public.agents[1]).unwrap();
    assert_eq!((profile.id.as_str(), model), ("claude", "opus"));
    // 選んでいないエージェントは既定。モデルの前後の空白は除く。
    let (profile, model) = public.agent_connection(&public.agents[0]).unwrap();
    assert_eq!(
        (profile.id.as_str(), model),
        ("compatible", "example-model")
    );
    // 既定のエフォートは、その種類の接続で選べるときだけ使う。
    let effort = public.default_effort(ProviderKind::Claude);
    assert_eq!(effort.as_deref(), Some("xhigh"));
    assert_eq!(public.default_effort(ProviderKind::Gemini), None);
    assert_eq!(public.avatar_of(&Member::User).0, Avatar::Template(2));
    let member = Member::Agent(public.agents[1].key.clone());
    assert_eq!(public.avatar_of(&member).0, face);

    // 選んだ接続と既定の接続が消えたら、残った最初の接続。
    app.core.settings.connections.pop();
    app.core.settings.provider = Some("gone".to_owned());
    chooses_like_core(&mut app);
    let public = app.snapshot();
    let (profile, model) = public.agent_connection(&public.agents[1]).unwrap();
    assert_eq!(
        (profile.id.as_str(), model),
        ("compatible", "example-model")
    );
    app.core.settings.connections.clear();
    chooses_like_core(&mut app);
    let public = app.snapshot();
    assert!(public.agent_connection(&public.agents[1]).is_none());

    // アーカイブして読み込んでいないエージェントのアイコンも、選んだ物のまま。
    let gone = app.core.agents[1].key.clone();
    app.archive_agent_with_undo(1, ArchiveCause::Archive);
    // アーカイブしただけではメモリに残るので、起動し直した形にする。
    app.core.agents.remove(1);
    chooses_like_core(&mut app);
    let public = app.snapshot();
    assert!(public.agent(&gone).is_none());
    let member = Member::Agent(gone);
    assert_eq!(public.avatar_of(&member), app.core.avatar_of(&member));
    assert_eq!(public.avatar_of(&member).0, face);
}
