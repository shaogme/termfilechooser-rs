use std::collections::HashMap;

use termfilechooser_domain::RequestMode;
use zbus::{
    Connection, Result as ZbusResult,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use crate::{
    BACKEND_OBJECT_PATH,
    service::{BackendInvocation, BackendService},
};

struct BackendCall {
    handle: OwnedObjectPath,
    app_id: String,
    parent_window: String,
    title: String,
    options: HashMap<String, OwnedValue>,
}

#[derive(Clone)]
pub struct BackendInterface {
    service: BackendService,
}

impl BackendInterface {
    pub fn new(service: BackendService) -> Self {
        Self { service }
    }

    pub async fn register(&self, connection: &Connection) -> ZbusResult<()> {
        connection
            .object_server()
            .at(BACKEND_OBJECT_PATH, self.clone())
            .await?;
        Ok(())
    }

    fn invocation(call: BackendCall, mode: RequestMode) -> BackendInvocation {
        BackendInvocation {
            handle: call.handle.to_string(),
            app_id: call.app_id,
            parent_window: call.parent_window,
            title: call.title,
            mode,
            options: call.options,
        }
    }

    async fn dispatch(
        &self,
        call: BackendCall,
        mode: RequestMode,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.service.dispatch(Self::invocation(call, mode)).await
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl BackendInterface {
    #[zbus(name = "OpenFile")]
    async extern "Rust" fn open_file(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.dispatch(
            BackendCall {
                handle,
                app_id,
                parent_window,
                title,
                options,
            },
            RequestMode::OpenFile,
        )
        .await
    }

    #[zbus(name = "SaveFile")]
    async extern "Rust" fn save_file(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.dispatch(
            BackendCall {
                handle,
                app_id,
                parent_window,
                title,
                options,
            },
            RequestMode::SaveFile,
        )
        .await
    }
}
