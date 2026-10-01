//! The retain step: what enters Knowledge.
//!
//! `null_form` keeps nothing: records and parts live only for the pass that made them. `dolt`
//! appends the records and their parts to Knowledge, with the lineage from part to record, and
//! makes one Dolt commit for the pass.

use std::sync::Arc;

use serde_json::json;

use crate::errors::Result;
use crate::steps::Retain;
use crate::store::Store;
use crate::telemetry::StepContext;
use crate::values::{Component, Record};

fn read(records: &[Record], components: &[Component]) -> serde_json::Value {
    json!({"record_ids": records.iter().map(|r| &r.record_id).collect::<Vec<_>>(),
           "component_ids": components.iter().map(|c| &c.component_id).collect::<Vec<_>>()})
}

/// Nothing is kept.
pub struct NullRetain {
    pub store: Arc<Store>,
}

impl Retain for NullRetain {
    fn run(
        &self,
        cx: &mut StepContext,
        records: &[Record],
        components: &[Component],
    ) -> Result<()> {
        cx.read = read(records, components);
        cx.produced =
            json!({"kept": 0, "knowledge_records": self.store.knowledge_size(&cx.station())?});
        Ok(())
    }
}

/// Records and parts are appended to Knowledge. One commit per pass.
pub struct DoltRetain {
    pub store: Arc<Store>,
}

impl Retain for DoltRetain {
    fn run(
        &self,
        cx: &mut StepContext,
        records: &[Record],
        components: &[Component],
    ) -> Result<()> {
        let at = cx.station();
        self.store.add_records(records, &at)?;
        self.store.add_components(components, "retained", &at)?;
        let commit = self.store.commit(&format!(
            "Pass {}: {} records, {} parts",
            cx.pass,
            records.len(),
            components.len()
        ))?;
        cx.read = read(records, components);
        cx.produced = json!({"kept": records.len() + components.len(),
                             "knowledge_records": self.store.knowledge_size(&at)?, "commit": commit});
        Ok(())
    }
}
