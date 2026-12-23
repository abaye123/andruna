//! `WebView.postWebMessage` and the page's ends of `WebMessagePort`
//! channels (ADR 0117), through the DevTools `Runtime` domain.
//!
//! WebView2 has no message ports, and its own `PostWebMessage` neither
//! takes a target origin nor names the document it reaches. A message to
//! the page is therefore a script (`ports.js`) that checks the document's
//! origin in the document itself, in the same step that delivers the
//! message. It returns a function the host keeps as a DevTools object
//! (a [`Group`] of ports): an object belongs to its document, so a later
//! message on a port reaches that document or none, whatever navigated in
//! between. Messages of the page come back through a DevTools binding, in
//! order with the end of the document (`Runtime.executionContextsCleared`).

use super::*;

/// Ports of one document that share a page function.
struct Group {
    view: u32,
    /// The function's DevTools object; `None` until the page's answer.
    object: Option<String>,
    /// Calls that wait for the object, as `Runtime.callFunctionOn`
    /// arguments.
    queued: Vec<Value>,
}

#[derive(Default)]
pub(super) struct State {
    groups: HashMap<u64, Group>,
    /// The group of each port a page holds, by the port's name.
    ports: HashMap<String, u64>,
    next: u64,
    /// Views with the binding.
    bound: HashSet<u32>,
}

/// The binding's name. Pages see it; a call is only worth the port names
/// the caller knows, and they are random.
const BINDING: &str = "__andrunaPort";

/// Registers the DevTools events on a new view.
pub(super) fn add_handlers(id: u32, wv: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = Default::default();
    // SAFETY: DevTools protocol registrations on this thread; the handlers
    // are COM objects WebView2 keeps until the view closes.
    unsafe {
        wv.GetDevToolsProtocolEventReceiver(w!("Runtime.bindingCalled"))?
            .add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        from_page(id, &get_str!(a, ParameterObjectAsJson));
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        wv.GetDevToolsProtocolEventReceiver(w!("Runtime.executionContextsCleared"))?
            .add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, _| {
                    document_gone(id);
                    Ok(())
                })),
                &mut token,
            )?;
    }
    Ok(())
}

/// A DevTools call; `done` gets the result, `None` when it failed.
fn call(
    wv: &ICoreWebView2,
    method: PCWSTR,
    params: &Value,
    done: impl Fn(Option<Value>) + 'static,
) {
    let done = std::rc::Rc::new(done);
    let d = done.clone();
    // SAFETY: a DevTools call on this thread; the handler is a COM object
    // WebView2 keeps until it completes.
    let r = unsafe {
        wv.CallDevToolsProtocolMethod(
            method,
            &hs(&params.to_string()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, result| {
                d(hr.ok().and_then(|()| serde_json::from_str(&result).ok()));
                Ok(())
            })),
        )
    };
    if r.is_err() {
        done(None);
    }
}

/// `postMessage`, `portMessage` and `portClose` of view `id`.
pub(super) fn command(id: u32, wv: &ICoreWebView2, c: Command, data: Vec<u8>) {
    // While the app decides on the credentials of the view's next page, the
    // page the message was for is gone (WebView2 shows an empty document),
    // and a DevTools call would cancel the request.
    if with_ui(|ui| auth::page_waiting(ui, id)).unwrap_or(false) {
        log(format_args!(
            "view {id}: a message to a page that is gone is dropped"
        ));
        if let Command::PostMessage { ports, .. } | Command::PortMessage { ports, .. } = c {
            closed(id, ports);
        }
        return;
    }
    let text = String::from_utf8_lossy(&data);
    match c {
        Command::PostMessage { origin, ports, .. } => post(id, wv, &origin, &text, ports),
        Command::PortMessage { port, ports, .. } => {
            let args = arguments("post", &port, &text, &ports);
            to_port(id, wv, &port, args, ports)
        }
        Command::PortClose { port, .. } => {
            let args = arguments("close", &port, "", &[]);
            to_port(id, wv, &port, args, Vec::new());
            if let Some(Some(group)) = with_ui(|ui| ui.messages.ports.remove(&port)) {
                release(wv, group);
            }
        }
        _ => {}
    }
}

fn arguments(op: &str, port: &str, data: &str, ports: &[String]) -> Value {
    json!([{"value": op}, {"value": port}, {"value": data}, {"value": ports}])
}

/// The script that gives a message (the JSON text of a string) to the
/// document, if its origin is `target` (a browser origin or `*`).
fn post_script(target: &str, data: &str, ports: &[String]) -> String {
    format!(
        "{}({},{},{},{})",
        include_str!("../ports.js").trim_end(),
        json!(target),
        json!(data),
        json!(ports),
        json!(BINDING)
    )
}

fn post(id: u32, wv: &ICoreWebView2, origin: &str, data: &str, ports: Vec<String>) {
    let Some(target) = url::target_origin(origin) else {
        // No document has such an origin.
        log(format_args!("view {id}: a message to no origin is dropped"));
        closed(id, ports);
        return;
    };
    let new = with_ui(|ui| {
        let bind = !ports.is_empty() && ui.messages.bound.insert(id);
        ui.messages.next += 1;
        let g = ui.messages.next;
        if !ports.is_empty() {
            ui.messages.groups.insert(
                g,
                Group {
                    view: id,
                    object: None,
                    queued: Vec::new(),
                },
            );
            for p in &ports {
                ui.messages.ports.insert(p.clone(), g);
            }
        }
        (g, bind)
    });
    let Some((group, bind)) = new else { return };
    if bind {
        // Every document of the view has it from now on.
        call(
            wv,
            w!("Runtime.addBinding"),
            &json!({"name": BINDING}),
            |_| (),
        );
    }
    let params = json!({
        "expression": post_script(&target, data, &ports),
        "silent": true,
        "returnByValue": false,
    });
    call(wv, w!("Runtime.evaluate"), &params, move |r| {
        let object = r.and_then(|r| r["result"]["objectId"].as_str().map(str::to_string));
        opened(id, group, object);
    });
}

/// The page took the group's message (`object`), or it did not: another
/// origin's document, or none.
fn opened(id: u32, group: u64, object: Option<String>) {
    let Some(object) = object else {
        drop_groups(id, |n, _| n == group);
        return;
    };
    let ready = with_ui(|ui| {
        let wv = ui.views.get(&id)?.webview.clone()?;
        let g = ui.messages.groups.get_mut(&group)?;
        g.object = Some(object.clone());
        Some((wv, std::mem::take(&mut g.queued)))
    })
    .flatten();
    if let Some((wv, queued)) = ready {
        for args in queued {
            call_object(&wv, &object, args);
        }
        release(&wv, group);
    }
}

/// Lets the page's function go when no port of its group is left.
fn release(wv: &ICoreWebView2, group: u64) {
    let object = with_ui(|ui| {
        let m = &mut ui.messages;
        if m.ports.values().any(|g| *g == group) {
            return None;
        }
        // Without its object yet, it is released when that comes.
        m.groups.get(&group)?.object.as_ref()?;
        m.groups.remove(&group)?.object
    })
    .flatten();
    if let Some(o) = object {
        call(
            wv,
            w!("Runtime.releaseObject"),
            &json!({"objectId": o}),
            |_| (),
        );
    }
}

fn call_object(wv: &ICoreWebView2, object: &str, args: Value) {
    let params = json!({
        "objectId": object,
        "functionDeclaration": "function(o,n,d,p){this(o,n,d,p)}",
        "arguments": args,
        "silent": true,
        "returnByValue": true,
    });
    // It fails when the document is gone: so is the message.
    call(wv, w!("Runtime.callFunctionOn"), &params, |_| ());
}

/// A call for a port a page holds; `new` are the ports sent with it.
fn to_port(id: u32, wv: &ICoreWebView2, port: &str, args: Value, new: Vec<String>) {
    let Some(Some(group)) = with_ui(|ui| ui.messages.ports.get(port).copied()) else {
        // Its document is gone.
        closed(id, new);
        return;
    };
    let object = with_ui(|ui| {
        let m = &mut ui.messages;
        for p in new {
            m.ports.insert(p, group);
        }
        let g = m.groups.get_mut(&group)?;
        if g.object.is_none() {
            g.queued.push(args.clone());
        }
        g.object.clone()
    })
    .flatten();
    if let Some(o) = object {
        call_object(wv, &o, args);
    }
}

/// A page's message on a port it holds (`Runtime.bindingCalled`).
fn from_page(id: u32, params: &str) {
    let Some((port, data, ports)) = page_message(params) else {
        return;
    };
    let known = with_ui(|ui| {
        let m = &mut ui.messages;
        let group = *m.ports.get(&port)?;
        if m.groups.get(&group).is_none_or(|g| g.view != id) {
            return None;
        }
        // A name is new, or the page made it up.
        if ports.iter().any(|p| m.ports.contains_key(p)) {
            return None;
        }
        for p in &ports {
            m.ports.insert(p.clone(), group);
        }
        Some(())
    })
    .flatten();
    if known.is_some() {
        emit(
            "portMessage",
            json!({"id": id, "port": port, "data": data, "ports": ports}),
        );
    }
}

/// The port, data (JSON text; `null`: not a string) and sent ports of a binding call.
fn page_message(params: &str) -> Option<(String, Value, Vec<String>)> {
    let p: Value = serde_json::from_str(params).ok()?;
    if p["name"] != BINDING {
        return None;
    }
    let m: Value = serde_json::from_str(p["payload"].as_str()?).ok()?;
    let ports = m["ports"]
        .as_array()?
        .iter()
        .map(|n| n.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    let data = m["data"].as_str().map_or(Value::Null, |s| json!(s));
    Some((m["port"].as_str()?.to_string(), data, ports))
}

/// The view's document is gone with its ports. A group without its object
/// was sent to the next document, whose answer is still to come.
fn document_gone(id: u32) {
    drop_groups(id, |_, g| g.object.is_some());
}

/// A view closes.
pub(super) fn drop_view(id: u32) {
    with_ui(|ui| {
        ui.messages.bound.remove(&id);
    });
    drop_groups(id, |_, _| true);
}

fn drop_groups(id: u32, which: impl Fn(u64, &Group) -> bool) {
    let ports = with_ui(|ui| {
        let m = &mut ui.messages;
        m.groups.retain(|n, g| g.view != id || !which(*n, g));
        let State { groups, ports, .. } = m;
        ports
            .extract_if(|_, g| !groups.contains_key(g))
            .map(|(name, _)| name)
            .collect()
    })
    .unwrap_or_default();
    closed(id, ports);
}

/// Tells the Java side that no page holds these ports any more.
fn closed(id: u32, ports: Vec<String>) {
    if !ports.is_empty() {
        emit("portsClosed", json!({"id": id, "ports": ports}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_messages_parse() {
        let of = |payload: Value| {
            page_message(&json!({"name": BINDING, "payload": payload.to_string()}).to_string())
        };
        assert_eq!(
            of(json!({"port": "a", "data": "x\u{2028}\"", "ports": ["a.1"]})),
            Some(("a".into(), json!("x\u{2028}\""), vec!["a.1".into()]))
        );
        assert_eq!(
            of(json!({"port": "a", "data": null, "ports": []})),
            Some(("a".into(), Value::Null, vec![]))
        );
        assert_eq!(of(json!({"port": 3, "data": "x", "ports": []})), None);
        assert_eq!(of(json!({"port": "a", "data": "x", "ports": [1]})), None);
        assert_eq!(page_message(r#"{"name":"other","payload":"{}"}"#), None);
        assert_eq!(page_message("no json"), None);
    }

    #[test]
    fn a_message_is_data_in_its_script() {
        let s = post_script("https://a.example", "');alert(1)//\"", &["p".into()]);
        assert!(
            s.ends_with(r#"})("https://a.example","');alert(1)//\"",["p"],"__andrunaPort")"#),
            "{s}"
        );
    }
}
