//! Esperar um contêiner acabar, sem prender a conexão de quem desistiu.

use anyhow::Result;
use rd_engine::util::Moment;

use super::http::{gone, Conn, Request};
use super::Api;

pub fn wait(api: &Api, id: &str, r: &Request, c: &mut Conn) -> Result<()> {
    let since = Moment::from(std::time::SystemTime::now());
    let engine = api.engine_for(&c.who)?;
    let rec = engine.get_container(id)?;
    let id = rec.config.id.clone();
    let until = r.q("condition");
    // O cliente do Docker só liga o contêiner depois de ver esta resposta começar.
    let mut out = c.stream(&[("Content-Type", "application/json")])?;
    let mut code = None;
    let mut over = matches!(until, "" | "not-running") && !rec.state.status.is_active();
    if over {
        code = Some(rec.state.exit_code.unwrap_or(0));
    }
    let mut left = false;
    if !over {
        engine.events(Some(since), None, &mut |event| {
            match event {
                Some(e) if e.id == id && e.kind == "container" => match e.action.as_str() {
                    "die" => {
                        code = e.attributes.get("exitCode").and_then(|c| c.parse().ok());
                        over = until == "next-exit";
                    }
                    "destroy" => over = true,
                    _ => {}
                },
                Some(_) => {}
                None => {
                    left = gone(out.peer());
                    if matches!(until, "" | "not-running") {
                        match engine.get_container(&id) {
                            Ok(rec) if rec.state.status.is_active() => {}
                            Ok(rec) => (code, over) = (rec.state.exit_code, true),
                            Err(_) => over = true,
                        }
                    }
                }
            }
            !over && !left
        })?;
    }
    if !left {
        out.json(&serde_json::json!({"StatusCode": code.unwrap_or(0)}))?;
        out.finish()?;
    }
    Ok(())
}
