//! `stet models` — inspect and configure role-based model routing (gate, compile, audit, draft, embed).

use std::path::Path;

use serde_json::json;
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};

use crate::{emit_json, try_daemon_rpc};

pub(crate) fn run_models_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    use stet_vault::v8::{ModelRole, ModelRoleSlot, SetModelRoutingRequest};

    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };

    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "Usage: stet models <SUBCOMMAND>\n\n\
                 SUBCOMMANDS:\n  \
                   status | list\n      \
                     Show configured and effective models for gate, compile, audit, draft, and embed\n  \
                   set <gate|compile|audit|draft|embed> <provider/model> [--endpoint <url>] [--api-key-env <ENV>] [--disable|--enable]\n      \
                     Assign a cheap or specific model route to a role slot\n  \
                   clear <gate|compile|audit|draft|embed|all>\n      \
                     Clear explicit vault routing for a role slot\n  \
                   chat-fallback <on|off>\n      \
                     Toggle whether `draft` may fall back to the active chat model (`gate`, `compile` & `audit` never do)"
            );
            Ok(())
        }
        "status" | "list" => {
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "get_model_routing", json!({}))
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.get_model_routing().map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                for eff in [
                    &overview.effective.gate,
                    &overview.effective.compile,
                    &overview.effective.audit,
                    &overview.effective.draft,
                    &overview.effective.embed,
                    &overview.effective.code_embed,
                ] {
                    println!(
                        "{:<10} enabled={:<5} route={:<32} source={:<18} endpoint={} key_env={}",
                        eff.role.as_str(),
                        eff.enabled,
                        eff.route.as_deref().unwrap_or("(unset)"),
                        eff.source,
                        eff.endpoint.as_deref().unwrap_or("-"),
                        match (&eff.api_key_env, eff.api_key_present) {
                            (Some(env_name), true) => format!("{env_name} (set)"),
                            (Some(env_name), false) => format!("{env_name} (missing)"),
                            (None, _) => "-".to_owned(),
                        }
                    );
                }
            }
            Ok(())
        }
        "set" => {
            let role_raw = rest.first().ok_or(
                "models set requires <gate|compile|audit|draft|embed|code_embed> and <route>",
            )?;
            let role = ModelRole::parse(role_raw).ok_or_else(|| {
                format!("unknown model role `{role_raw}` (expected gate|compile|audit|draft|embed|code_embed)")
            })?;
            let mut route: Option<String> = None;
            let mut endpoint: Option<String> = None;
            let mut api_key_env: Option<String> = None;
            let mut enabled: Option<bool> = Some(true);
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--endpoint" => {
                        let v = rest.get(i + 1).ok_or("--endpoint requires a URL")?;
                        endpoint = Some(v.clone());
                        i += 2;
                    }
                    "--api-key-env" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or("--api-key-env requires an env var name")?;
                        api_key_env = Some(v.clone());
                        i += 2;
                    }
                    "--disable" => {
                        enabled = Some(false);
                        i += 1;
                    }
                    "--enable" => {
                        enabled = Some(true);
                        i += 1;
                    }
                    arg if arg.starts_with("--") => {
                        return Err(format!("unknown `stet models set` flag `{arg}`"))
                    }
                    pos => {
                        if route.is_some() {
                            return Err(format!("unexpected extra argument `{pos}`"));
                        }
                        route = Some(pos.to_owned());
                        i += 1;
                    }
                }
            }
            let slot = ModelRoleSlot {
                route,
                endpoint,
                api_key_env,
                enabled,
            };
            if slot.route.is_none() && slot.endpoint.is_none() && slot.enabled != Some(false) {
                return Err(
                    "models set requires a <provider/model> route, --endpoint, or --disable".into(),
                );
            }
            let mut req = SetModelRoutingRequest::default();
            match role {
                ModelRole::Gate => req.gate = Some(slot),
                ModelRole::Compile => req.compile = Some(slot),
                ModelRole::Audit => req.audit = Some(slot),
                ModelRole::Draft => req.draft = Some(slot),
                ModelRole::Embed => req.embed = Some(slot),
                ModelRole::CodeEmbed => req.code_embed = Some(slot),
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "set_model_routing", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.set_model_routing(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                println!("Updated `{}` model routing.", role.as_str());
            }
            Ok(())
        }
        "clear" => {
            let target = rest
                .first()
                .ok_or("models clear requires <gate|compile|audit|draft|embed|code_embed|all>")?;
            let roles = if target.eq_ignore_ascii_case("all") {
                ModelRole::ALL.to_vec()
            } else {
                vec![ModelRole::parse(target).ok_or_else(|| {
                    format!("unknown model role `{target}` (expected gate|compile|audit|draft|embed|code_embed|all)")
                })?]
            };
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let req = SetModelRoutingRequest {
                clear_roles: roles,
                ..SetModelRoutingRequest::default()
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "set_model_routing", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.set_model_routing(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                println!("Cleared model routing for `{target}`.");
            }
            Ok(())
        }
        "chat-fallback" => {
            let flag_raw = rest
                .first()
                .ok_or("models chat-fallback requires <on|off>")?;
            let flag = match flag_raw.trim().to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "yes" => true,
                "off" | "false" | "0" | "no" => false,
                _ => return Err("models chat-fallback expects `on` or `off`".into()),
            };
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let req = SetModelRoutingRequest {
                allow_chat_fallback_for_draft: Some(flag),
                ..SetModelRoutingRequest::default()
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "set_model_routing", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.set_model_routing(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                println!(
                    "Set allow_chat_fallback_for_draft = {}",
                    overview.config.allow_chat_fallback_for_draft
                );
            }
            Ok(())
        }
        other => Err(format!("unknown `stet models` subcommand `{other}`")),
    }
}
