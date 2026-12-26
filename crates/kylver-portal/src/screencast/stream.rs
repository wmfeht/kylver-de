// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use zbus::zvariant::{Array, Dict, OwnedValue, Str, Structure, StructureBuilder, Type, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCastStreamInfo {
    pub node_id: u32,
    pub id: String,
    pub position: (i32, i32),
    pub size: (i32, i32),
    pub source_type: u32,
    pub mapping_id: String,
}

impl ScreenCastStreamInfo {
    #[must_use]
    pub fn to_portal_entry(&self) -> (u32, HashMap<String, OwnedValue>) {
        let mut props = HashMap::with_capacity(5);
        props.insert(
            "id".to_owned(),
            OwnedValue::from(Str::from(self.id.clone())),
        );
        if let Ok(pos) = OwnedValue::try_from(Value::Structure(Structure::from(self.position))) {
            props.insert("position".to_owned(), pos);
        }
        if let Ok(size) = OwnedValue::try_from(Value::Structure(Structure::from(self.size))) {
            props.insert("size".to_owned(), size);
        }
        props.insert("source_type".to_owned(), OwnedValue::from(self.source_type));
        props.insert(
            "mapping_id".to_owned(),
            OwnedValue::from(Str::from(self.mapping_id.clone())),
        );
        (self.node_id, props)
    }
}

pub fn encode_streams_owned_value(
    streams: &[ScreenCastStreamInfo],
) -> Result<OwnedValue, zbus::zvariant::Error> {
    let elem_sig = <(u32, HashMap<String, OwnedValue>) as Type>::SIGNATURE;
    let mut array = Array::new(elem_sig);
    for stream in streams {
        let (node_id, props) = stream.to_portal_entry();
        let dict = Dict::from(props);
        let tuple = StructureBuilder::new()
            .add_field(node_id)
            .append_field(Value::Dict(dict))
            .build()?;
        array.append(Value::Structure(tuple))?;
    }
    OwnedValue::try_from(Value::Array(array))
}

pub struct StartedMediaStream {
    pub info: ScreenCastStreamInfo,
    stop_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for StartedMediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartedMediaStream")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl StartedMediaStream {
    #[must_use]
    pub fn new(info: ScreenCastStreamInfo, stop_fn: impl FnOnce() + Send + 'static) -> Self {
        Self {
            info,
            stop_fn: Some(Box::new(stop_fn)),
        }
    }

    pub fn stop(&mut self) {
        if let Some(cb) = self.stop_fn.take() {
            cb();
        }
    }
}

impl Drop for StartedMediaStream {
    fn drop(&mut self) {
        self.stop();
    }
}
