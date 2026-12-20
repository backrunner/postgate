use crate::error::PostGateError;
use rmcp::{
    model::{Resource, ResourceTemplate},
    ErrorData,
};
use serde::Serialize;

pub(super) fn resource(uri: &str, name: &str, description: &str) -> Resource {
    Resource::new(uri, name)
        .with_description(description)
        .with_mime_type("application/json")
}

pub(super) fn resource_template(
    uri_template: &str,
    name: &str,
    description: &str,
) -> ResourceTemplate {
    ResourceTemplate::new(uri_template, name)
        .with_description(description)
        .with_mime_type("application/json")
}

pub(super) fn to_json<T: Serialize>(value: T) -> Result<String, String> {
    serde_json::to_string_pretty(&value).map_err(|e| e.to_string())
}

pub(super) fn to_value<T: Serialize>(
    result: crate::error::Result<T>,
) -> Result<serde_json::Value, ErrorData> {
    let value = result.map_err(to_error_data)?;
    serde_json::to_value(value).map_err(|e| ErrorData::internal_error(e.to_string(), None))
}

pub(super) fn to_error_data(error: PostGateError) -> ErrorData {
    match error {
        PostGateError::NotFound(msg) => ErrorData::resource_not_found(msg, None),
        PostGateError::InvalidState(msg) | PostGateError::RuleParse(msg) => {
            ErrorData::invalid_params(msg, None)
        }
        other => ErrorData::internal_error(other.to_string(), None),
    }
}

impl From<PostGateError> for String {
    fn from(error: PostGateError) -> Self {
        error.to_string()
    }
}
