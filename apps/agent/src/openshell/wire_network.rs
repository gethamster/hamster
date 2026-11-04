//! Closed decoding for the exact native policy subset this VM runtime can prove.
use prost::{
    DecodeError, Message,
    encoding::{DecodeContext, WireType},
};
use system_sandbox_placement_policy::{
    FilesystemPolicy as FilesystemFields, LandlockPolicy as LandlockFields,
    ProcessPolicy as ProcessFields,
};

macro_rules! closed {
    ($name:ident, $fields:ident, [$($tag:literal),+]) => {
        #[derive(Clone, PartialEq, Debug, Default)]
        pub struct $name(pub $fields);
        impl Message for $name {
            fn encode_raw(&self, buf: &mut impl bytes::BufMut) { self.0.encode_raw(buf); }
            // prost 0.14 exposes no replacement constructor for custom Message decoders.
            #[allow(deprecated)]
            fn merge_field(&mut self, tag: u32, wire_type: WireType, buf: &mut impl bytes::Buf, ctx: DecodeContext) -> Result<(), DecodeError> {
                if ![$($tag),+].contains(&tag) { return Err(DecodeError::new("unsupported native network policy field")); }
                self.0.merge_field(tag, wire_type, buf, ctx)
            }
            fn encoded_len(&self) -> usize { self.0.encoded_len() }
            fn clear(&mut self) { self.0.clear(); }
        }
    };
}
#[derive(Clone, PartialEq, Message)]
pub struct VmPolicyFields {
    #[prost(uint32, tag = "1")]
    pub version: u32,
    #[prost(message, optional, tag = "2")]
    pub filesystem: Option<FilesystemPolicy>,
    #[prost(message, optional, tag = "3")]
    pub landlock: Option<LandlockPolicy>,
    #[prost(message, optional, tag = "4")]
    pub process: Option<ProcessPolicy>,
    #[prost(map = "string,message", tag = "5")]
    pub network_policies: std::collections::HashMap<String, NetworkRule>,
}
closed!(VmPolicy, VmPolicyFields, [1, 2, 3, 4, 5]);
closed!(FilesystemPolicy, FilesystemFields, [1, 2, 3]);
closed!(LandlockPolicy, LandlockFields, [1]);
closed!(ProcessPolicy, ProcessFields, [1, 2]);
#[derive(Clone, PartialEq, Message)]
pub struct NetworkRuleFields {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, repeated, tag = "2")]
    pub endpoints: Vec<NetworkEndpoint>,
    #[prost(message, repeated, tag = "3")]
    pub binaries: Vec<NetworkBinary>,
}
closed!(NetworkRule, NetworkRuleFields, [1, 2, 3]);
#[derive(Clone, PartialEq, Message)]
pub struct NetworkBinaryFields {
    #[prost(string, tag = "1")]
    pub path: String,
}
closed!(NetworkBinary, NetworkBinaryFields, [1]);
#[derive(Clone, PartialEq, Message)]
pub struct NetworkEndpointFields {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(uint32, tag = "2")]
    pub port: u32,
    #[prost(string, tag = "3")]
    pub protocol: String,
    #[prost(int32, tag = "4")]
    pub tls: i32,
    #[prost(int32, tag = "5")]
    pub enforcement: i32,
    #[prost(uint32, repeated, tag = "9")]
    pub ports: Vec<u32>,
    #[prost(string, tag = "27")]
    pub token_grant_owner: String,
}
closed!(
    NetworkEndpoint,
    NetworkEndpointFields,
    [1, 2, 3, 4, 5, 9, 27]
);

#[cfg(test)]
pub struct LoadedPolicy;
#[cfg(test)]
impl tonic::server::UnaryService<super::PolicyStatusRequest> for LoadedPolicy {
    type Response = super::PolicyStatus;
    type Future = std::future::Ready<Result<tonic::Response<Self::Response>, tonic::Status>>;
    fn call(&mut self, request: tonic::Request<super::PolicyStatusRequest>) -> Self::Future {
        let runtime = match request
            .metadata()
            .get("x-openshell-runtime")
            .and_then(|v| v.to_str().ok())
        {
            Some("standard") => crate::openshell::runtime::Runtime::Standard,
            _ => crate::openshell::runtime::Runtime::Docker,
        };
        let version = request.into_inner().version;
        std::future::ready(Ok(tonic::Response::new(super::PolicyStatus {
            active_version: version,
            revision: Some(super::PolicyRevision {
                version,
                policy_hash: "a".repeat(64),
                status: 2,
                policy: Some(crate::openshell::network::native_for_runtime(
                    &crate::openshell::network_profile::Profile::empty(),
                    runtime,
                )),
            }),
        })))
    }
}
