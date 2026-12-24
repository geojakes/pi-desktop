//! pi-host passes the same suite through its session API, the way the app
//! talks to it.

#![cfg(unix)]

mod common;

host_conformance::conformance_tests!(common::api_harness());
