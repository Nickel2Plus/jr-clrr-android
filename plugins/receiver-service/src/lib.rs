//! Starts and stops an Android foreground service while the receiver runs.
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
        self.call("start")
    }

    pub fn stop(&self) -> Result<(), String> {
        self.call("stop")
    }

    #[cfg(target_os = "android")]
    fn call(&self, command: &str) -> Result<(), String> {
        self.handle
            .run_mobile_plugin::<serde_json::Value>(command, ())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "android"))]
    fn call(&self, _command: &str) -> Result<(), String> {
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
