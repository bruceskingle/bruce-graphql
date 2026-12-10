pub mod error;

use display_json::DisplayAsJsonPretty;
use serde::{Deserialize, Serialize};

pub use error::{Error, GraphQLJsonError};

mod traits;
pub mod types;
pub use traits::{
    GraphQL, GraphQLCaller, GraphQLQueryParams, GraphQLType, NoParams, NoProgress, ParamBuffer, ProgressMonitor,
    TokenManager,
};

/// Bruce IDs, from the bruce-id crate, re-exported so that generated record types and the applications using them
/// name `bruce_graphql::bruce_id::BruceId` and need no dependency of their own.
pub use bruce_id;
pub mod record;
pub mod redact;
pub mod store;

/// serde, for the code which `bruce_graphql_builder::records` generates, so that an application using records needs
/// no serde dependency of its own.
pub use serde;
/// serde_json, for the same reason as serde.
pub use serde_json;

mod request_manager;
pub use request_manager::RequestManager;
mod authenticated_request_manager;
pub use authenticated_request_manager::AuthenticatedRequestManager;

pub trait GraphQLQueryBuilder<Q: GraphQLQuery<R>, R: GraphQLResponse> {
    fn build(self) -> Result<Q, error::Error>;
}
pub trait GraphQLQuery<R: GraphQLResponse> {
    fn get_query(&self) -> String;
    fn get_request_name() -> &'static str;
    fn get_variables(&self) -> Result<std::string::String, serde_json::Error>;
}

pub trait GraphQLResponse: serde::de::DeserializeOwned + Serialize {}

#[derive(Serialize, Deserialize, Debug, DisplayAsJsonPretty)]
#[serde(rename_all = "camelCase")]
struct GraphQLResponseStructure {
    errors: Option<Vec<GraphQLJsonError>>,
    data: serde_json::Value,
}
