//! Jarvis's own Wayland protocols, from the XML in `protocols/`.

#![allow(
    missing_docs,
    non_upper_case_globals,
    non_camel_case_types,
    unused_imports
)]
#![allow(clippy::all)]

/// The client side.
pub mod client {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/jarvis-embedding-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/jarvis-embedding-v1.xml");
}

/// The server side.
pub mod server {
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::backend as wayland_backend;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/jarvis-embedding-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/jarvis-embedding-v1.xml");
}
