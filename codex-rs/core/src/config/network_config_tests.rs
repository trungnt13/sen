use super::ConfigBuilder;
use super::config_fixture::load_base_config;
use super::resolve_bootstrap_auth_route_config;
use super::resolve_bootstrap_http_client_factory;
use super::resolve_bootstrap_respect_system_proxy;
use codex_config::CONFIG_TOML_FILE;
use codex_config::FeatureRequirementsToml;
use codex_config::RequirementSource;
use codex_config::Sourced;
use codex_config::config_toml::ConfigToml;
use codex_config::test_support::CloudConfigBundleFixture;
use core_test_support::TempDirExt;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;
use tempfile::TempDir;

#[tokio::test]
async fn respect_system_proxy_feature_resolves_enabled() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let config = load_base_config(
        codex_home.abs(),
        ConfigToml {
            features: Some(
                toml::from_str(
                    r#"
respect_system_proxy = true
"#,
                )
                .expect("valid features"),
            ),
            ..Default::default()
        },
    )
    .await?;

    assert!(config.respect_system_proxy);
    assert_eq!(
        config.http_client_factory().outbound_proxy_policy(),
        codex_http_client::OutboundProxyPolicy::RespectSystemProxy
    );
    assert_eq!(
        config
            .auth_route_config()
            .http_client_factory()
            .outbound_proxy_policy(),
        codex_http_client::OutboundProxyPolicy::RespectSystemProxy
    );
    assert_eq!(
        config
            .plugins_config_input()
            .remote_plugin_service_config(/*runtime_auth*/ None),
        codex_core_plugins::remote::RemotePluginServiceConfig::new(
            config.chatgpt_base_url,
            codex_http_client::HttpClientFactory::new(
                codex_http_client::OutboundProxyPolicy::RespectSystemProxy,
            ),
            /*product_sku*/ None,
        )
    );
    Ok(())
}

#[test]
fn bootstrap_respect_system_proxy_honors_feature_requirements() -> std::io::Result<()> {
    let configured = ConfigToml {
        features: Some(
            toml::from_str(
                r#"
respect_system_proxy = true
"#,
            )
            .expect("valid features"),
        ),
        ..Default::default()
    };
    let disabled = Sourced::new(
        FeatureRequirementsToml {
            entries: BTreeMap::from([("respect_system_proxy".to_string(), false)]),
            ..Default::default()
        },
        RequirementSource::Unknown,
    );
    assert!(!resolve_bootstrap_respect_system_proxy(
        &configured,
        Some(&disabled)
    )?);
    assert_eq!(
        resolve_bootstrap_auth_route_config(&configured, Some(&disabled))?
            .http_client_factory()
            .outbound_proxy_policy(),
        codex_http_client::OutboundProxyPolicy::ReqwestDefault
    );
    assert!(
        resolve_bootstrap_http_client_factory(&configured, Some(&disabled))?
            .allows_system_proxy_fallback()
    );

    let configured = ConfigToml::default();
    let enabled = Sourced::new(
        FeatureRequirementsToml {
            entries: BTreeMap::from([("respect_system_proxy".to_string(), true)]),
            ..Default::default()
        },
        RequirementSource::Unknown,
    );
    assert!(resolve_bootstrap_respect_system_proxy(
        &configured,
        Some(&enabled)
    )?);
    assert_eq!(
        resolve_bootstrap_auth_route_config(&configured, Some(&enabled))?
            .http_client_factory()
            .outbound_proxy_policy(),
        codex_http_client::OutboundProxyPolicy::RespectSystemProxy
    );
    assert!(
        !resolve_bootstrap_http_client_factory(&configured, Some(&enabled))?
            .allows_system_proxy_fallback()
    );
    assert!(
        resolve_bootstrap_http_client_factory(&configured, /*feature_requirements*/ None)?
            .allows_system_proxy_fallback()
    );
    Ok(())
}

#[tokio::test]
async fn system_proxy_fallback_config_matches_bootstrap() -> std::io::Result<()> {
    for (features, expected_fallback, expected_policy) in [
        (
            "",
            true,
            codex_http_client::OutboundProxyPolicy::ReqwestDefault,
        ),
        (
            "respect_system_proxy = false",
            true,
            codex_http_client::OutboundProxyPolicy::ReqwestDefault,
        ),
        (
            "system_proxy_fallback = false",
            false,
            codex_http_client::OutboundProxyPolicy::ReqwestDefault,
        ),
        (
            "respect_system_proxy = true",
            false,
            codex_http_client::OutboundProxyPolicy::RespectSystemProxy,
        ),
        (
            "respect_system_proxy = true\nsystem_proxy_fallback = false",
            false,
            codex_http_client::OutboundProxyPolicy::RespectSystemProxy,
        ),
    ] {
        let codex_home = TempDir::new()?;
        std::fs::write(
            codex_home.path().join(CONFIG_TOML_FILE),
            format!("[features]\n{features}\n"),
        )?;
        let config = ConfigBuilder::without_managed_config_for_tests()
            .codex_home(codex_home.path().to_path_buf())
            .build()
            .await?;
        let bootstrap = ConfigToml {
            features: Some(toml::from_str(features).expect("valid feature configuration")),
            ..Default::default()
        };
        let factory =
            resolve_bootstrap_http_client_factory(&bootstrap, /*feature_requirements*/ None)?;
        assert_eq!(
            factory.allows_system_proxy_fallback(),
            expected_fallback,
            "{features}"
        );
        assert_eq!(
            factory.outbound_proxy_policy(),
            expected_policy,
            "{features}"
        );
        assert_eq!(config.http_client_factory(), factory, "{features}");
        assert_eq!(
            config.auth_route_config().http_client_factory(),
            &factory,
            "{features}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn system_proxy_fallback_honors_feature_requirements() -> std::io::Result<()> {
    for (configured, required) in [(true, false), (false, true)] {
        let cfg = ConfigToml {
            features: Some(
                toml::from_str(&format!("system_proxy_fallback = {configured}"))
                    .expect("valid features"),
            ),
            ..Default::default()
        };
        let requirements = Sourced::new(
            FeatureRequirementsToml {
                entries: BTreeMap::from([("system_proxy_fallback".to_string(), required)]),
                ..Default::default()
            },
            RequirementSource::Unknown,
        );
        let bootstrap = resolve_bootstrap_http_client_factory(&cfg, Some(&requirements))?;
        assert_eq!(bootstrap.allows_system_proxy_fallback(), required);
        let codex_home = TempDir::new()?;
        std::fs::write(
            codex_home.path().join(CONFIG_TOML_FILE),
            format!("[features]\nsystem_proxy_fallback = {configured}\n"),
        )?;
        let config = ConfigBuilder::without_managed_config_for_tests()
            .codex_home(codex_home.path().to_path_buf())
            .cloud_config_bundle(
                CloudConfigBundleFixture::loader_with_enterprise_requirement(format!(
                    "[features]\nsystem_proxy_fallback = {required}\n"
                )),
            )
            .build()
            .await?;
        assert_eq!(config.http_client_factory(), bootstrap);
    }
    Ok(())
}

#[tokio::test]
async fn respect_system_proxy_cli_override_enables_feature() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    std::fs::write(
        codex_home.path().join(CONFIG_TOML_FILE),
        r#"
[features]
respect_system_proxy = false
"#,
    )?;

    let config = ConfigBuilder::without_managed_config_for_tests()
        .codex_home(codex_home.path().to_path_buf())
        .cli_overrides(vec![(
            "features.respect_system_proxy".to_string(),
            toml::Value::Boolean(true),
        )])
        .build()
        .await?;

    assert!(config.respect_system_proxy);
    Ok(())
}
