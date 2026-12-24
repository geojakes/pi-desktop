//! pi-host passes the host conformance suite.

#![cfg(unix)]

mod common;

host_conformance::conformance_tests!(common::harness(&[]));
