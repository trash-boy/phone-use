//! Optional browser transport for the same bounded WindowReader protocol as
//! native ADB. Only a process is reused. 'W' reads a fresh hierarchy. A
//! guarded preview starts with 'P' and cannot finish before its frame ('F').
use crate::js::*;
use base64::Engine;
use futures_channel::oneshot;
use js_sys::Uint8Array;
use std::{
    cell::{Cell, RefCell},
    time::Duration,
};
use wasm_bindgen::{JsCast, JsValue};

const MAX_XML: usize = 8 * 1024 * 1024;
const MAX_IDLE_MS: f64 = 10_000.;
struct Process {
    controller: JsValue,
    writer: JsValue,
    reader: JsValue,
    last: f64,
    read_once: bool,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = call(&self.controller, "abort", &[]);
    }
}
struct OnCancel(JsValue, JsValue);
impl Drop for OnCancel {
    fn drop(&mut self) {
        let _ = call(&self.0, "removeEventListener", &["abort".into(), self.1.clone()]);
    }
}
impl Process {
    fn new() -> Option<Self> {
        Some(Self {
            controller: ctor("AbortController", &[]).ok()?,
            writer: JsValue::UNDEFINED,
            reader: JsValue::UNDEFINED,
            last: now(),
            read_once: false,
        })
    }
    fn fresh(&self) -> bool {
        (0. ..MAX_IDLE_MS).contains(&(now() - self.last)) && !truth(&get(&get(&self.controller, "signal"), "aborted"))
    }
    fn watch(&self, signal: &JsValue) -> Option<OnCancel> {
        abort_check(signal).ok()?;
        let controller = self.controller.clone();
        let abort = callback(move |_| {
            let _ = call(&controller, "abort", &[]);
            JsValue::UNDEFINED
        });
        call(signal, "addEventListener", &["abort".into(), abort.clone()]).ok()?;
        Some(OnCancel(signal.clone(), abort))
    }
    async fn open(&mut self, options: &JsValue, command: &str) -> Option<()> {
        if self.reader.is_undefined() {
            let process =
                invoke(options, "openWindowReader", &[command.into(), get(&self.controller, "signal")]).await.ok()?;
            self.writer = call(&get(&process, "stdin"), "getWriter", &[]).ok()?;
            self.reader = call(&get(&process, "stdout"), "getReader", &[]).ok()?;
        }
        Some(())
    }
    async fn exchange(
        &mut self,
        options: &JsValue,
        command: &str,
        signal: &JsValue,
        frame: Option<oneshot::Receiver<()>>,
    ) -> Option<String> {
        let _watch = self.watch(signal)?;
        self.open(options, command).await?;
        abort_check(signal).ok()?;
        let request = if frame.is_some() { b'P' } else { b'W' };
        invoke(&self.writer, "write", &[Uint8Array::from(&[request][..]).into()]).await.ok()?;
        if let Some(frame) = frame {
            frame.await.ok()?;
            abort_check(signal).ok()?;
            invoke(&self.writer, "write", &[Uint8Array::from(&b"F"[..]).into()]).await.ok()?;
        }
        let mut bytes = Vec::new();
        let mut end = None;
        loop {
            abort_check(signal).ok()?;
            let chunk = invoke(&self.reader, "read", &[]).await.ok()?;
            if truth(&get(&chunk, "done")) {
                return None;
            }
            let data = get(&chunk, "value").dyn_into::<Uint8Array>().ok()?;
            let size = data.length() as usize;
            let at = bytes.len();
            if size == 0 || size > MAX_XML + 4 - at {
                return None;
            }
            bytes.resize(at + size, 0);
            data.copy_to(&mut bytes[at..]);
            if end.is_none() && bytes.len() >= 4 {
                let len = u32::from_be_bytes(bytes[..4].try_into().ok()?) as usize;
                if !(1..=MAX_XML).contains(&len) {
                    return None;
                }
                end = Some(len + 4);
            }
            if let Some(expected) = end
                && bytes.len() >= expected
            {
                abort_check(signal).ok()?;
                if bytes.len() != expected {
                    return None;
                }
                bytes.drain(..4);
                let xml = String::from_utf8(bytes).ok()?;
                return phone_use_android::window_reader_envelope(&xml).then_some(xml);
            }
        }
    }
}

pub(super) struct Reader {
    command: String,
    process: RefCell<Option<Process>>,
    retry_at: Cell<f64>,
    frame_tx: Cell<Option<oneshot::Sender<()>>>,
    frame_rx: Cell<Option<oneshot::Receiver<()>>>,
}
impl Reader {
    pub fn new(options: &JsValue) -> Option<Self> {
        if !get(options, "openWindowReader").is_function() {
            return None;
        }
        let encoded = get(options, "windowReaderDex").as_string()?;
        if encoded.len() > 32768 {
            return None;
        }
        let dex = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
        let command = format!("exec 2>/dev/null\n{}", phone_use_android::window_reader_command(&dex)?);
        Some(Self {
            command,
            process: RefCell::new(None),
            retry_at: Cell::new(0.),
            frame_tx: Cell::default(),
            frame_rx: Cell::default(),
        })
    }

    /// Called under the executor lock. Replace both ends even if a previous
    /// read never reached capture or its transport was in backoff.
    pub fn begin(&self, preview: bool) {
        let (tx, rx) = preview.then(oneshot::channel).unzip();
        self.frame_tx.set(tx);
        self.frame_rx.set(rx);
    }

    pub fn frame_sender(&self) -> Option<oneshot::Sender<()>> {
        self.frame_tx.take()
    }

    /// Overlap only the private process spawn with an explicit calculator
    /// launch. Until the next read sends W, the helper waits on stdin without
    /// connecting UiAutomation. Never wait for a slow spawn or retry a launch.
    pub async fn during_launch(
        &self,
        options: &JsValue,
        signal: &JsValue,
        launch: impl Future<Output = phone_use_protocol::Response>,
    ) -> phone_use_protocol::Response {
        use futures_util::future::{Either, select};
        if self.retry_at.get() > now() || self.process.borrow().as_ref().is_some_and(Process::fresh) {
            return launch.await;
        }
        self.process.take();
        let Some(mut process) = Process::new() else { return launch.await };
        let Some(_watch) = process.watch(signal) else { return launch.await };
        let reply = {
            let open = std::pin::pin!(process.open(options, &self.command));
            let launch = std::pin::pin!(launch);
            match select(launch, open).await {
                Either::Left((reply, _)) => return reply,
                Either::Right((None, launch)) => return launch.await,
                Either::Right((Some(()), launch)) => launch.await,
            }
        };
        if matches!(reply, phone_use_protocol::Response::Text { .. }) && abort_check(signal).is_ok() && process.fresh()
        {
            self.process.replace(Some(process));
        }
        reply
    }

    pub async fn read(&self, options: &JsValue, signal: &JsValue, budget: Duration) -> Option<String> {
        if budget < Duration::from_millis(150) || self.retry_at.get() > now() {
            return None;
        }
        // If a deadline or a cancelled outer observation drops this future,
        // its private reader closes and no late reply reaches the next read.
        let mut process = self.process.take().filter(Process::fresh).or_else(Process::new)?;
        let limit = budget.min(Duration::from_millis(1500));
        let frame = self.frame_rx.take().filter(|_| process.read_once);
        match phone_use_runtime::time::timeout(limit, process.exchange(options, &self.command, signal, frame)).await {
            Ok(Some(xml)) => {
                process.last = now();
                process.read_once = true;
                self.process.replace(Some(process));
                Some(xml)
            }
            _ => {
                if abort_check(signal).is_ok() {
                    self.retry_at.set(now() + 30000.);
                }
                None
            }
        }
    }
}
