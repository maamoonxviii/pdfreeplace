//! Web Worker entry: one engine, messages are postcard byte buffers (transferred).
mod engine;

#[cfg(target_arch = "wasm32")]
fn main() {
    use std::cell::RefCell;

    use js_sys::{Array, Uint8Array};
    use protocol::{Envelope, Request};
    use wasm_bindgen::{JsCast, JsValue, prelude::Closure};
    use web_sys::{DedicatedWorkerGlobalScope, MessageEvent};

    console_error_panic_hook::set_once();
    thread_local! { static ENGINE: RefCell<engine::Engine> = RefCell::new(engine::Engine::default()); }

    let scope: DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
    let out = scope.clone();
    let onmessage = Closure::<dyn Fn(MessageEvent)>::new(move |msg: MessageEvent| {
        let bytes = Uint8Array::new(&msg.data()).to_vec();
        let (id, reply) = match protocol::decode::<Request>(&bytes) {
            Ok(Envelope { id, body }) => (id, ENGINE.with(|e| e.borrow_mut().handle(body))),
            Err(e) => (0, protocol::Response::Error(format!("bad message: {e}"))),
        };
        let buf = Uint8Array::from(protocol::encode(id, &reply).as_slice());
        let transfer = Array::of1(&buf.buffer());
        let _ = out.post_message_with_transfer(&buf, &transfer);
    });
    scope.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    onmessage.forget();
    // tell the interface we're ready (messages sent before this would be lost)
    let _ = scope.post_message(&JsValue::from_str("ready"));
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("the engine worker only runs in a browser; `cargo test` covers it natively");
}
