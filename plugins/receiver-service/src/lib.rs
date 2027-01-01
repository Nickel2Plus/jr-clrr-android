//! Starts and stops an Android foreground service while the receiver runs,
//! and starts SDR Driver's rtl_tcp server before each reception.
//! The service holds a partial wake lock and shows the ongoing "受信中"
//! notification, so Android keeps the process (and its receiver threads)
//! running with the screen off or the app in the background. Elsewhere the
//! calls do nothing.
use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, Runtime,
};

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "io.jrradio.receiver.service";

pub struct ReceiverService<R: Runtime> {
    #[cfg(target_os = "android")]
    handle: tauri::plugin::PluginHandle<R>,
    #[cfg(not(target_os = "android"))]
    _marker: std::marker::PhantomData<fn() -> R>,
}

impl<R: Runtime> ReceiverService<R> {
    /// Must be called while the app is in the foreground (a user action):
    /// Android refuses to start foreground services from the background.
    pub fn start(&self) -> Result<(), String> {
        self.call("start", serde_json::Value::Null)
    }

    pub fn stop(&self) -> Result<(), String> {
        self.call("stop", serde_json::Value::Null)
    }

    /// Start SDR Driver's rtl_tcp server with rtl_tcp `arguments` and wait
    /// until it is ready. Blocks: call from a worker thread. The error is a
    /// message for the user.
    pub fn open_driver(&self, arguments: &str) -> Result<(), String> {
        self.call("openDriver", serde_json::json!({ "arguments": arguments }))
    }

    #[cfg(target_os = "android")]
    fn call(&self, command: &str, payload: serde_json::Value) -> Result<(), String> {
        use tauri::plugin::mobile::PluginInvokeError;
        self.handle
            .run_mobile_plugin::<serde_json::Value>(command, payload)
            .map(|_| ())
            .map_err(|e| match e {
                // The plugin's own message, without the error kind wrapper.
                PluginInvokeError::InvokeRejected(rejected) => rejected
                    .message
                    .unwrap_or_else(|| "操作に失敗しました".into()),
                other => other.to_string(),
            })
    }

    #[cfg(not(target_os = "android"))]
    fn call(&self, _command: &str, _payload: serde_json::Value) -> Result<(), String> {
        Ok(())
    }
}

pub trait ReceiverServiceExt<R: Runtime> {
    fn receiver_service(&self) -> &ReceiverService<R>;
}

impl<R: Runtime, T: Manager<R>> ReceiverServiceExt<R> for T {
    fn receiver_service(&self) -> &ReceiverService<R> {
        self.state::<ReceiverService<R>>().inner()
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("receiver-service")
        .setup(|app, _api| {
            #[cfg(target_os = "android")]
            let handle =
                _api.register_android_plugin(PLUGIN_IDENTIFIER, "ReceiverServicePlugin")?;
            app.manage(ReceiverService::<R> {
                #[cfg(target_os = "android")]
                handle,
                #[cfg(not(target_os = "android"))]
                _marker: std::marker::PhantomData,
            });
            Ok(())
        })
        .build()
}
