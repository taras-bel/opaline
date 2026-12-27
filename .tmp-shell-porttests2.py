import io

p = 'crates/opaline-tools/src/shell.rs'
src = io.open(p, encoding='utf-8').read()

# find and replace the broken test I added
start = src.find('    #[test]\n    fn proxy_entries_inherit_scope_ports_and_fail_closed_on_uncovered() {')
assert start > 0, 'broken test present'
end_marker = '''        crate::sandbox_policy::reset_config_dir_for_tests();
    }

'''
end = src.find(end_marker, start)
assert end > 0
end += len(end_marker)

fixed = '''    #[test]
    fn proxy_entries_inherit_scope_ports_and_fail_closed_on_uncovered() {
        use crate::sandbox_policy::{parse_egress_target, SandboxEgressPolicy};
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let config_tmp = tempfile::tempdir().unwrap();
        let old = std::env::var("OPALINE_CONFIG_DIR").ok();
        unsafe { std::env::set_var("OPALINE_CONFIG_DIR", config_tmp.path()) };
        let scope = serde_json::json!({
            "version": 1,
            "scope_id": "eng1",
            "engagement_note": "port plumbing test fixture",
            "expires_at_unix": 4_000_000_000u64,
            "targets": [
                {"host_or_cidr": "lab.example.com", "ports": [8080]},
                {"host_or_cidr": "10.0.0.0/24", "ports": []}
            ],
            "max_rate_per_sec": 10
        });
        std::fs::write(config_tmp.path().join("security-scope.json"), scope.to_string()).unwrap();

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

        match old {
            Some(v) => unsafe { std::env::set_var("OPALINE_CONFIG_DIR", v) },
            None => unsafe { std::env::remove_var("OPALINE_CONFIG_DIR") },
        }
    }

'''
src = src[:start] + fixed + src[end:]
io.open(p, 'w', encoding='utf-8', newline='\n').write(src)
print('test rewritten with real schema')
