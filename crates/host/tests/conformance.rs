//! pi-host passes the host conformance suite.

mod common;

host_conformance::conformance_tests!(common::harness(&[]));
