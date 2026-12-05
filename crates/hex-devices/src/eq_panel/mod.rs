//! Pure GPUI-free EQ panel math: frequency axes normalization, authored
//! response sampling, node coordinates, grouped node movement, and selection
//! transitions shared by `hex-ui` and `hex-sandbox`.

pub mod axes;
pub mod group_move;
pub mod node_geometry;
pub mod sampling;
pub mod selection;
