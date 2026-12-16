//! Browsing the files inside a Fab pack without downloading it: classifying manifest files,
//! resolving Unreal package dependencies from package headers, and planning selective downloads.
pub mod deps;
pub mod header;
pub mod index;
pub mod ops;
pub mod plan;
