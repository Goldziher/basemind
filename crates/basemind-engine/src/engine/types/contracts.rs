//! Request and answer of `basemind code contracts` (#685). CLI-only (ADR-0047 decision 1): these
//! types never reach `tools/list`, so their docs are for the reader of the code, not an agent's
//! schema.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::LifecycleNotice;
use crate::path::RelPath;

/// Findings listed per kind when `limit` is absent.
pub const LIMIT_DEFAULT: u32 = 100;

/// The most findings listed per kind.
pub const LIMIT_MAX: u32 = 10_000;

/// `basemind code contracts`: the gRPC services a repository provides and the generated-stub clients
/// that consume them, linked by canonical contract id (`grpc::pkg.Svc/Method`).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContractsParams {
    /// List only the findings: providers with no consumer, consumers with no provider and ambiguous
    /// matches. The matched links are left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<bool>,
    /// Only contracts with a provider or a consumer in a file at this path or under this directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Findings listed per kind (default 100, at most 10,000); the counts cover the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// A place in a file: the evidence behind a provider or a consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContractSite {
    pub path: RelPath,
    /// 1-based line.
    pub line: u32,
}

/// A contract with a provider and at least one consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContractLink {
    /// Canonical id: `grpc::pkg.Svc/Method`.
    pub id: String,
    /// The `rpc` declaration in a `.proto` file.
    pub provider: ContractSite,
    /// The client calls that reach it.
    pub consumers: Vec<ContractSite>,
}

/// A `.proto` `rpc` no client call reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrphanProvider {
    pub id: String,
    pub provider: ContractSite,
    /// Files that construct a stub of the service without calling this method: a stub handed to
    /// other code reaches the method out of sight.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stub_files: Vec<RelPath>,
}

/// A generated-stub client of a service no indexed `.proto` file declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrphanConsumer {
    /// The service name the stub constructor spells (`Billing` for `NewBillingClient`).
    pub service: String,
    /// The stub constructor.
    pub evidence: ContractSite,
}

/// One provider a client call could reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContractCandidate {
    pub id: String,
    pub provider: ContractSite,
}

/// A client call that matches the methods of more than one contract, none picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AmbiguousConsumer {
    pub consumer: ContractSite,
    /// The method name the call spells.
    pub method: String,
    pub candidates: Vec<ContractCandidate>,
}

/// What `code contracts` counted, before `limit`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ContractCounts {
    /// `rpc` declarations indexed.
    pub providers: usize,
    /// Contracts with a provider and a consumer.
    pub linked: usize,
    pub orphan_providers: usize,
    pub orphan_consumers: usize,
    pub ambiguous: usize,
}

/// The answer of `basemind code contracts`.
#[derive(Debug, Serialize)]
pub struct ContractsResponse {
    pub counts: ContractCounts,
    /// Matched contracts; absent under `check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<ContractLink>>,
    pub orphan_providers: Vec<OrphanProvider>,
    pub orphan_consumers: Vec<OrphanConsumer>,
    pub ambiguous: Vec<AmbiguousConsumer>,
    /// Findings per kind that `limit` left out.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub omitted: BTreeMap<&'static str, usize>,
    /// What the analysis cannot see.
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}
