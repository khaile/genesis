#![warn(missing_docs)]

//! Genesis PDF work: page layout, rendering, text, and covers.
//!
//! The reader and the worker share [`page_layout`], and find and copy share
//! [`text_flow`], so geometry and text breaks are computed once.

mod image_regions;
pub mod links;
pub mod page_layout;
pub mod pdf;
pub mod text_flow;
pub mod text_layer;
pub mod thumbnails;
pub mod toc;
