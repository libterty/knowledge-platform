//! Reproducible baseline for comparing a review with and without the knowledge base.
//!
//! Fixtures are synthetic data. Nothing in a fixture is executed, and nothing here uses the network.
#![forbid(unsafe_code)]

mod apart;
pub mod case;
pub mod check;
pub mod cli;
pub mod error;
pub mod external;
pub mod format;
pub mod gate;
pub mod git;
pub mod gitbuild;
pub mod history;
pub mod labels;
pub mod normalize;
pub mod prepare;
pub mod relpath;
pub mod report;
pub mod review_output;
pub mod score;
pub mod taxonomy;
pub mod thresholds;
pub mod time;
pub mod treecheck;
pub mod visibility;
