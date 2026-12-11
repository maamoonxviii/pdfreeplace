//! The interface's handle on the engine worker: send a request, await its answer.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures_channel::oneshot;
use js_sys::{Array, Uint8Array};
use protocol::{Request, Response};
use wasm_bindgen::{JsCast, prelude::Closure};
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

const STOPPED: &str = "The engine stopped on this file: something in it couldn't be handled. Nothing was changed. Reload the page to go on; this file may need repairing first.";

#[derive(Default)]
struct Inner {
    ready: bool,
    queued: Vec<Vec<u8>>,
    pending: HashMap<u32, oneshot::Sender<Response>>,
    next: u32,
    /// the worker stopped (it ran into something it couldn't handle)
    dead: bool,
}

#[derive(Clone)]
pub struct Engine {
    worker: Worker,
    inner: Rc<RefCell<Inner>>,
}

thread_local! { static ENGINE: Engine = Engine::start(); }

impl Engine {
    /// The page's one engine (started on first use).
    pub fn get() -> Self {
        ENGINE.with(Clone::clone)
    }

    fn start() -> Self {
        let opts = WorkerOptions::new();
        opts.set_type(WorkerType::Module);
        let worker = Worker::new_with_options("./worker_loader.js", &opts).expect("the browser can start a worker");
        let inner: Rc<RefCell<Inner>> = Rc::default();
        let (w, i) = (worker.clone(), inner.clone());
        let onmessage = Closure::<dyn Fn(MessageEvent)>::new(move |msg: MessageEvent| {
            let data = msg.data();
            if data.is_string() {
                // "ready": send what was waiting
                let queued = {
                    let mut st = i.borrow_mut();
                    st.ready = true;
                    std::mem::take(&mut st.queued)
                };
                for q in queued {
                    post(&w, &q);
                }
                return;
            }
            let bytes = Uint8Array::new(&data).to_vec();
            if let Ok(env) = protocol::decode::<Response>(&bytes) {
                if let Some(tx) = i.borrow_mut().pending.remove(&env.id) {
                    let _ = tx.send(env.body);
                }
            }
        });
        worker.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        onmessage.forget();
        // the worker stopped: everyone waiting for an answer gets one (dropping
        // the senders), and so does everyone who asks later
        let i = inner.clone();
        let onerror = Closure::<dyn Fn(web_sys::Event)>::new(move |ev: web_sys::Event| {
            ev.prevent_default();
            let waiting = {
                let mut st = i.borrow_mut();
                st.dead = true;
                st.queued.clear();
                std::mem::take(&mut st.pending)
            };
            drop(waiting);
        });
        worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        worker.set_onmessageerror(Some(onerror.as_ref().unchecked_ref()));
        onerror.forget();
        Self { worker, inner }
    }

    pub async fn ask(&self, req: Request) -> Response {
        let (tx, rx) = oneshot::channel();
        let bytes = {
            let mut st = self.inner.borrow_mut();
            if st.dead {
                return Response::Error(STOPPED.into());
            }
            st.next += 1;
            let id = st.next;
            st.pending.insert(id, tx);
            let bytes = protocol::encode(id, &req);
            if !st.ready {
                st.queued.push(bytes);
                None
            } else {
                Some(bytes)
            }
        };
        if let Some(b) = bytes {
            post(&self.worker, &b);
        }
        rx.await.unwrap_or_else(|_| Response::Error(STOPPED.into()))
    }
}

fn post(worker: &Worker, bytes: &[u8]) {
    let buf = Uint8Array::from(bytes);
    let _ = worker.post_message_with_transfer(&buf, &Array::of1(&buf.buffer()));
}
