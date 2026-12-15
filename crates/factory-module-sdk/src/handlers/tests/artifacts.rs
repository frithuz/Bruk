use super::*;
use factory_module_api::{Capability, artifact::*};

struct Inventory;

impl Module for Inventory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.inventory"), "Inventory", "1")
            .with_capability(Capability::ArtifactExport)
            .with_artifact_exporter(Contribution {
                version: VERSION,
                contents: false,
            })
    }
    fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Self))
    }
}

impl Exporter for Inventory {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(None)
    }

    fn export(
        &self,
        _: &ModuleContext,
        _: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        _: &CancelToken,
    ) -> Outcome {
        assert!(reader.is_none());
        Outcome::Confirmed { receipt: None }
    }
}

#[test]
fn inventory_rejects_streams_receipts_over_limit_items_and_extra_context() {
    let (peer, registration) = connect_session(
        Session::new(Inventory, &[FEATURE], &[FEATURE]),
        Offer::default(),
        |_, _, _, _| panic!("no read service for inventory"),
    );
    assert_eq!(
        registration.artifact_exporter,
        Inventory.manifest().contributions.artifact_exporter
    );
    let call = |method, params| peer.call(method, params, &CancelToken::new(), WAIT);
    let example: Value = serde_json::from_str(include_str!(
        "../../../../../protocol/1.0/examples/artifact-export.json"
    ))
    .unwrap();
    let mut delivery = example["params"]["delivery"].clone();
    assert_eq!(
        call("artifact.export", json!({"delivery":delivery})),
        Err(RpcError::invalid())
    );
    delivery["manifest"]
        .as_object_mut()
        .unwrap()
        .remove("executions");
    let inventory = json!({"delivery":delivery});
    assert_eq!(
        call("artifact.export", inventory.clone()),
        Ok(json!({"status":"confirmed"}))
    );
    assert_eq!(
        call("telemetry.destination", json!({})),
        Err(RpcError::unknown())
    );
    assert_eq!(
        call(
            "artifact.restore",
            json!({"delivery":delivery,"receipt":"object-3"})
        ),
        Err(RpcError::invalid())
    );
    for (pointer, value) in [
        ("/reader", json!(1)),
        ("/pick_context", json!(1)),
        ("/delivery/manifest/byte_count", json!(MAX_BYTES + 1)),
        ("/delivery/manifest/path", json!("private")),
        ("/delivery/destination", json!(["public", "Label"])),
        ("/delivery/version", json!(2)),
    ] {
        let mut params = inventory.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        params.pointer_mut(parent).unwrap()[key] = value;
        assert_eq!(call("artifact.export", params), Err(RpcError::invalid()));
    }
    peer.close();
}
