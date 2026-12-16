//! Genesis: a small, local-first PDF reader with optional
//! Hugging Face Storage Bucket sync.

pub mod app;
pub mod assets;
pub mod build_info;
pub mod components;
pub mod config;
pub mod db;
pub mod fonts;
mod import;
pub mod library;
mod library_view;
mod page_layout;
pub mod paths;
pub mod pdf;
pub mod preferences;
pub mod text_flow;
pub mod text_layer;
pub mod theme;
pub mod thumbnails;
pub mod toc;
pub mod views;
