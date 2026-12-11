//! agentlink: a local broker + MCP server that lets AI coding agents
//! (Claude Code, Codex) message each other, delegate tasks and cross-review PRs.

pub mod broker;
pub mod chat_server;
pub mod cli;
pub mod client;
pub mod config;
pub mod hooks;
pub mod human;
pub mod install;
pub mod ipc;
pub mod launch;
pub mod mcp;
pub mod model;
pub mod paths;
pub mod procs;
pub mod runner;
pub mod sessions;
pub mod store;
pub mod wire;
