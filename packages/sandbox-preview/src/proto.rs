//! Exact unmodified OpenShell 0.1.6 protobuf contracts from sandbox-access/proto.
#[allow(dead_code, clippy::all, rustdoc::invalid_html_tags)]
pub(crate) mod openshell {
    pub mod datamodel {
        pub mod v1 {
            tonic::include_proto!("openshell.datamodel.v1");
        }
    }
    pub mod options {
        pub mod v1 {
            tonic::include_proto!("openshell.options.v1");
        }
    }
    pub mod sandbox {
        pub mod v1 {
            tonic::include_proto!("openshell.sandbox.v1");
        }
    }
    pub mod v1 {
        tonic::include_proto!("openshell.v1");
    }
}
