//! Column sizing and row selection for the workflow grids.
use nsh_base::{DataTableColumn, DataTableSelection};
use nsh_core::prelude::*;

pub(super) fn column(
    key: &'static str,
    title: &'static str,
    width: f32,
    grow: f32,
) -> DataTableColumn {
    let mut column = DataTableColumn::default();
    column.key = key.into();
    column.title = Some(title.into());
    column.width = Some(px(width));
    column.grow = Some(grow);
    column.cell_class = Some("px-1.5".into());
    column.header_class = Some("px-1.5".into());
    column
}

/// NSH treats None as uncontrolled. An empty selection clears a row when
/// filtering, paging, or a live update removes that record from the grid.
pub(super) fn selection(index: Option<usize>) -> DataTableSelection {
    let mut selection = DataTableSelection::default();
    selection.row = index.map(|row| row as u32);
    selection
}
