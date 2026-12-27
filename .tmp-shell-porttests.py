import io

p = 'crates/opaline-tools/src/shell.rs'
src = io.open(p, encoding='utf-8').read()
anchor = '''    #[tokio::test]
    async fn native_network_mapping_matches_the_egress_decision() {'''
assert src.count(anchor) == 1

addition = '''    #[test]
    fn entry_within_scope_uses_exact_containment_rules() {
        use crate::sandbox_policy::parse_egress_target;
        let scope_net = parse_egress_target("10.0.0.0/8").unwrap();
        let inside = parse_egress_target("10.1.0.0/16").unwrap();
        let outside = parse_egress_target("10.0.0.0/7").unwrap();
        let sibling = parse_egress_target("11.0.0.0/8").unwrap();
        assert!(entry_within_scope(&inside, &scope_net), "longer prefix with contained base is inside");
        assert!(!entry_within_scope(&outside, &scope_net), "shorter prefix reaches beyond the scope");
        assert!(!entry_within_scope(&sibling, &scope_net));
        let scope_dom = parse_egress_target("lab.example.com").unwrap();
        let sub = parse_egress_target("app.lab.example.com").unwrap();
        let evil = parse_egress_target("evillab.example.com").unwrap();
        assert!(entry_within_scope(&scope_dom, &scope_dom));
        assert!(entry_within_scope(&sub, &scope_dom));
        assert!(!entry_within_scope(&evil, &scope_dom), "suffix without the dot boundary is not containment");
        // Kinds never cross-contain.
        assert!(!entry_within_scope(&inside, &scope_dom));
    }

    #[test]
    fn proxy_entries_inherit_scope_ports_and_fail_closed_on_uncovered() {
        use crate::sandbox_policy::{parse_egress_target, SandboxEgressPolicy};
        use crate::security_scope::tests_support::write_scope_file;
        let _guard = crate::sandbox_policy::env_lock_for_tests();
        let dir = tempfile::tempdir().unwrap();
        crate::sandbox_policy::set_config_dir_for_tests(dir.path());
        write_scope_file(
            dir.path(),
            "eng1",
            r#"{"schema": 1, "id": "eng1", "expires_unix": 9999999999,
               "targets": [{"host_or_cidr": "lab.example.com", "ports": [8080]},
                           {"host_or_cidr": "10.0.0.0/24", "ports": []}]}"#,
        );
        let mut profile = profile_for(
            serde_json::json!({"command": "x", "sandbox": true}),
            SandboxEgressPolicy::DenyByDefault,
            &[],
        );
        profile.scope_id = Some("eng1".into());

        let lab = parse_egress_target("lab.example.com").unwrap();
        let entries = proxy_entries_with_ports(&[lab], &profile);
        assert_eq!(entries[0].ports, vec![8080], "the engagement port grant reaches the proxy verbatim");

        let net = parse_egress_target("10.0.0.0/24").unwrap();
        let entries = proxy_entries_with_ports(&[net], &profile);
        assert_eq!(entries[0].ports, vec![80, 443], "empty scope ports mean the web defaults");

        // An entry outside every scope target gets no ports at all —
        // fail-closed, because its grant is genuinely unknown.
        let stranger = parse_egress_target("pypi.org").unwrap();
        let entries = proxy_entries_with_ports(&[stranger], &profile);
        assert!(entries[0].ports.is_empty(), "uncovered entries are denied-by-empty, not defaulted open");

        // Without a scope the web defaults apply — the kern-consistent surface.
        profile.scope_id = None;
        let any = parse_egress_target("pypi.org").unwrap();
        let entries = proxy_entries_with_ports(&[any], &profile);
        assert_eq!(entries[0].ports, vec![80, 443]);
        crate::sandbox_policy::reset_config_dir_for_tests();
    }

'''
src = src.replace(anchor, addition + anchor)
io.open(p, 'w', encoding='utf-8', newline='\n').write(src)
print('tests added')
