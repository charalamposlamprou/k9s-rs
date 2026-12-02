//! Which columns a kind shows, and how an object becomes a [`Row`].

use kube::core::DynamicObject;

use super::registry::ResourceKind;
use super::row::{Health, Row};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColKind {
    Text,
    /// Sorted numerically, right-aligned.
    Number,
    /// Drawn from [`Row::created`]; the cell itself is empty.
    Age,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub kind: ColKind,
}

impl Column {
    fn new(name: &str, kind: ColKind) -> Self {
        Self { name: name.into(), kind }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Projector {
    Generic,
}

/// The columns after NAMESPACE and NAME, which every table has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSet {
    pub columns: Vec<Column>,
    projector: Projector,
}

impl ColumnSet {
    pub fn for_kind(_kind: &ResourceKind) -> Self {
        Self { columns: vec![Column::new("AGE", ColKind::Age)], projector: Projector::Generic }
    }

    pub fn project(&self, obj: &DynamicObject) -> Row {
        let meta = &obj.metadata;
        let namespace = meta.namespace.clone().unwrap_or_default();
        let name = meta.name.clone().unwrap_or_default();
        let key = meta.uid.clone().unwrap_or_else(|| format!("{namespace}/{name}"));
        let created = meta.creation_timestamp.as_ref().map(|t| t.0.as_second());
        let labels = meta.labels.iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
        let (cells, health) = match self.projector {
            Projector::Generic => (vec![String::new()], Health::Ok),
        };
        Row { key, namespace, name, cells: cells.into(), created, health, labels }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::registry::Registry;
    use serde_json::json;

    pub fn object(value: serde_json::Value) -> DynamicObject {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn generic_row_from_metadata() {
        let kind = Registry::builtin().lookup("cm").unwrap().clone();
        let cols = ColumnSet::for_kind(&kind);
        let row = cols.project(&object(json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "cfg", "namespace": "shop", "uid": "u1",
                         "creationTimestamp": "2026-01-01T00:00:00Z", "labels": {"app": "web"}}
        })));
        assert_eq!((row.key.as_str(), row.namespace.as_str(), row.name.as_str()), ("u1", "shop", "cfg"));
        assert_eq!(row.created, Some(1767225600));
        assert_eq!(&*row.labels, &[("app".to_string(), "web".to_string())]);
        assert_eq!(row.cells.len(), cols.columns.len());
    }
}
