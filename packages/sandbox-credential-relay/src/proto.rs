//! Unmodified, checksum-pinned OpenShell protocol definitions.
#![allow(clippy::all, rustdoc::invalid_html_tags)]
pub mod openshell {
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
    pub mod extension {
        pub mod v1 {
            tonic::include_proto!("openshell.extension.v1");
        }
    }
    pub mod credentials {
        pub mod v1 {
            tonic::include_proto!("openshell.credentials.v1");
        }
    }
    pub mod v1 {
        tonic::include_proto!("openshell.v1");
    }
}
