//! Clustering, person matching, group_and_sort, knee filter, edit-style
//! training aggregation. Style engine (LLM-free interpolation) and
//! keyword clustering land later in M8.

pub mod clustering;
pub mod culling_config;
pub mod edit_guardrails;
pub mod eval;
pub mod face_aggregate;
pub mod face_cluster;
pub mod face_expression;
pub mod grouping;
pub mod key_people;
pub mod keywords;
pub mod persons;
pub mod relevance_filter;
pub mod selection;
pub mod sets;
pub mod style_engine;
pub mod taste;
pub mod training;
pub mod vectors;
