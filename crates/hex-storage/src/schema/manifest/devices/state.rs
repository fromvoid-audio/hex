//! Compact device state (base64 payload, host trims, asset references) and A/B comparison DTOs.
use super::*;

// ---------------------------------------------------------------------------
// Compact device state (base64 payload, host trims, asset references)
// ---------------------------------------------------------------------------

pub(super) struct TypeIdSer(pub(super) DeviceTypeId);
impl Serialize for TypeIdSer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let s = self
            .0
            .as_str()
            .map_err(|_| serde::ser::Error::custom("invalid device provider id"))?;
        serializer.serialize_str(s)
    }
}

#[derive(Serialize)]
pub(in super::super) struct DeviceStateSer {
    type_id: TypeIdSer,
    state_version: u32,
    payload: String,
    input_gain_millidb: i32,
    output_gain_millidb: i32,
    asset_references: Vec<AssetRefDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DeviceStateDe<'a> {
    #[serde(borrow)]
    type_id: Cow<'a, str>,
    state_version: u32,
    #[serde(borrow)]
    payload: Cow<'a, str>,
    input_gain_millidb: i32,
    output_gain_millidb: i32,
    #[serde(deserialize_with = "read_asset_refs")]
    asset_references: Vec<AssetRefDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct AssetRefDto {
    slot: u32,
    asset: u64,
}

fn read_asset_refs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<AssetRefDto>, D::Error> {
    bounded(d, MAX_DEVICE_ASSET_REFERENCES)
}

impl DeviceStateSer {
    pub(in super::super) fn from_model(state: &NativeDeviceState) -> Result<Self, StorageError> {
        let type_id = state.type_id();
        type_id
            .as_str()
            .map_err(|_| StorageError::Invalid("invalid device provider id"))?;
        Ok(Self {
            type_id: TypeIdSer(type_id),
            state_version: state.state_version(),
            payload: STANDARD.encode(state.payload()),
            input_gain_millidb: state.input_gain_millidb(),
            output_gain_millidb: state.output_gain_millidb(),
            asset_references: state
                .asset_references()
                .iter()
                .map(|r| AssetRefDto {
                    slot: r.slot.value(),
                    asset: r.asset.value(),
                })
                .collect(),
        })
    }
}

impl DeviceStateDe<'_> {
    pub(in super::super) fn into_model(self) -> Result<NativeDeviceState, StorageError> {
        let type_id = DeviceTypeId::new(self.type_id.as_ref())
            .map_err(|_| StorageError::Invalid("invalid device provider id"))?;
        let max_bytes = if type_id == hex_plugin_state::TYPE_ID {
            MAX_STORED_VST3_DEVICE_STATE_BYTES
        } else if type_id == hex_plugin_state::clap::TYPE_ID {
            hex_lattice_contract::MAX_STORED_CLAP_DEVICE_STATE_BYTES
        } else {
            hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES
        };
        if self.payload.len() > max_bytes.div_ceil(3) * 4 {
            return Err(StorageError::Invalid("device state payload exceeds limit"));
        }
        let payload = STANDARD
            .decode(self.payload.as_bytes())
            .map_err(|_| StorageError::Invalid("invalid base64 device state payload"))?;
        if payload.len() > max_bytes {
            return Err(StorageError::Invalid("device state payload exceeds limit"));
        }
        let refs = self
            .asset_references
            .into_iter()
            .map(|r| {
                Ok(DeviceAssetReference {
                    slot: DeviceAssetSlot::new(r.slot)
                        .map_err(|_| StorageError::Invalid("invalid device asset slot"))?,
                    asset: DeviceAssetKey::new(r.asset)
                        .map_err(|_| StorageError::Invalid("invalid device asset identity"))?,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        NativeDeviceState::new(type_id, self.state_version, payload)
            .and_then(|s| s.with_input_gain_millidb(self.input_gain_millidb))
            .and_then(|s| s.with_output_gain_millidb(self.output_gain_millidb))
            .and_then(|s| s.with_asset_references(refs))
            .map_err(|_| StorageError::Invalid("invalid device state metadata"))
    }
}

// ---------------------------------------------------------------------------
// Comparison (A/B)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in super::super) enum VariantDto {
    A,
    B,
}

#[derive(Serialize)]
pub(in super::super) struct ComparisonSer {
    active: VariantDto,
    inactive: DeviceStateSer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ComparisonDe<'a> {
    active: VariantDto,
    #[serde(borrow)]
    inactive: DeviceStateDe<'a>,
}

impl ComparisonSer {
    pub(super) fn from_model(comparison: &DeviceComparison) -> Result<Self, StorageError> {
        Ok(Self {
            active: match comparison.active() {
                DeviceVariant::A => VariantDto::A,
                DeviceVariant::B => VariantDto::B,
            },
            inactive: DeviceStateSer::from_model(comparison.inactive())?,
        })
    }
}

impl ComparisonDe<'_> {
    pub(super) fn into_model(self) -> Result<DeviceComparison, StorageError> {
        Ok(DeviceComparison::new(
            match self.active {
                VariantDto::A => DeviceVariant::A,
                VariantDto::B => DeviceVariant::B,
            },
            self.inactive.into_model()?,
        ))
    }
}
