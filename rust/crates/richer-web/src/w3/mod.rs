//! W3 routes: strategy library CRUD + validation (spec §5, JS baseline
//! `093732b3` `src/web/routes/strategy-library.routes.js` + `StrategyLibraryService.js`).

use serde_json::Value;

use richer_strategy::strategy::value::JsVal;

use crate::app::WebAppState;
use crate::http::{Request, Response};
use crate::js;
use crate::w2::{is_get, match_pattern, route_params, qv};

pub mod strategy_library;

pub use strategy_library::{
    create, create_js, get_by_id, get_usage, list, remove, update, update_js, ServiceError,
};

fn fail(error: ServiceError, fallback_status: u16) -> Response {
    let status = match error.status {
        Some(code) if code != 0 => code,
        _ => fallback_status,
    };
    crate::w2::error_json(status, &error.message)
}

fn ok_data(status: u16, data: Value) -> Response {
    if status == 200 {
        crate::w2::ok_data(data)
    } else {
        let mut map = serde_json::Map::new();
        map.insert("success".to_string(), Value::Bool(true));
        map.insert("data".to_string(), data);
        crate::w2::json_response(status, &Value::Object(map))
    }
}

fn handle_list(state: &WebAppState) -> Response {
    match list(state) {
        Ok(data) => ok_data(200, data),
        Err(err) => fail(err, 500),
    }
}

fn handle_create(state: &WebAppState, req: &Request) -> Response {
    let name = match crate::w2::body_prop(req, "name") {
        Some(JsVal::String(s)) if !str_is_blank(&s) => s,
        _ => return crate::w2::error_json(400, "name 必填"),
    };
    let definition = match crate::w2::body_prop(req, "definition") {
        Some(v) => v,
        None => {
            return crate::w2::error_json(
                400,
                "definition 必填（策略包：buyLegs/sellLegs/burstCooldown）",
            )
        }
    };
    let description = crate::w2::body_prop(req, "description");
    match create_js(state, &name, description.as_ref(), &definition) {
        Ok(data) => ok_data(201, data),
        Err(err) => fail(err, 500),
    }
}

fn handle_get_by_id(state: &WebAppState, id: &str) -> Response {
    match get_by_id(state, id) {
        Ok(data) => ok_data(200, data),
        Err(err) => fail(err, 404),
    }
}

fn handle_update(state: &WebAppState, req: &Request, id: &str) -> Response {
    let name = match crate::w2::body_prop(req, "name") {
        Some(JsVal::String(s)) if !str_is_blank(&s) => s,
        _ => return crate::w2::error_json(400, "name 必填"),
    };
    let expected_version = match crate::w2::body_prop(req, "expectedVersion") {
        Some(JsVal::Number(n)) if n.is_finite() && n.fract() == 0.0 => n,
        _ => return crate::w2::error_json(400, "expectedVersion 必填（乐观并发）"),
    };
    let definition = match crate::w2::body_prop(req, "definition") {
        Some(v) => v,
        None => {
            return crate::w2::error_json(
                400,
                "definition 必填（策略包：buyLegs/sellLegs/burstCooldown）",
            )
        }
    };
    let description = crate::w2::body_prop(req, "description");
    match update_js(
        state,
        id,
        &name,
        description.as_ref(),
        &definition,
        expected_version,
    ) {
        Ok(data) => ok_data(200, data),
        Err(err) => fail(err, 500),
    }
}

fn handle_delete(state: &WebAppState, id: &str) -> Response {
    match remove(state, id) {
        Ok(data) => ok_data(200, data),
        Err(err) => fail(err, 500),
    }
}

fn handle_usage(state: &WebAppState, id: &str) -> Response {
    match get_usage(state, id) {
        Ok(data) => ok_data(200, data),
        Err(err) => fail(err, 500),
    }
}

pub fn str_is_blank(s: &str) -> bool {
    richer_strategy::numeric::js_trim(s).is_empty()
}

/// W3 route dispatch in baseline registration order. Returns `None` when no
/// W3 route matches (caller falls through to pages / 404).
pub fn dispatch(state: &WebAppState, req: &Request) -> Option<Response> {
    let path = req.path();

    if is_get(req) {
        if match_pattern(path, &["api", "strategy-library"]).is_some() {
            return Some(handle_list(state));
        }
        if let Some(p) = route_params!(match_pattern(path, &["api", "strategy-library", ":id"])) {
            return Some(handle_get_by_id(state, &p[0]));
        }
        if let Some(p) = route_params!(match_pattern(path, &["api", "strategy-library", ":id", "usage"])) {
            return Some(handle_usage(state, &p[0]));
        }
    }

    if req.method_is("POST") {
        if match_pattern(path, &["api", "strategy-library"]).is_some() {
            return Some(handle_create(state, req));
        }
    }

    if req.method_is("PUT") {
        if let Some(p) = route_params!(match_pattern(path, &["api", "strategy-library", ":id"])) {
            return Some(handle_update(state, req, &p[0]));
        }
    }

    if req.method_is("DELETE") {
        if let Some(p) = route_params!(match_pattern(path, &["api", "strategy-library", ":id"])) {
            return Some(handle_delete(state, &p[0]));
        }
    }

    None
}
