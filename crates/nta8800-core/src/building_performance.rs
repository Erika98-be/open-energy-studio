//! End-to-end unverified energy performance of a building with one or more
//! calculation zones and one or more heating, hot-water and cooling
//! systems: space-heating chains + hot water (chapter 13) + cooling
//! (chapter 10) + lighting (chapter 14) + declared other services → `E_EPus` per carrier
//! (5.20/5.21) → on-site electricity self-use and export (5.22–5.26) →
//! primary fossil energy `EPTot` (5.9–5.14, table 5.2) and renewable energy
//! `EPrenTot` (5.29–5.31, 5.39, table 5.4) → indicators with the rounding of
//! `indicators_draft`.
//!
//! Checked against NTA 8800:2025+C1:2026 chapter 5: storage correction
//! 5.14a/5.14b (page 85), `f_BACS` (§5.5.8, page 100) and the operational
//! CO2 emission of §5.5.6.1 with table 5.3 (page 97). External heat, hot
//! water and cold use the forfait factors of tables 5.2–5.4 or annex P
//! values (§5.8, `annex_p`); with a quality declaration EP_Tot and RER are
//! calculated twice (EMGverklaring and EMGforf, §5.3.1). A collective
//! heat-pump source adds `Q_HD;hp;in;bron` at its own factors (5.20,
//! 9.6.8.1.1.2.3). Exported heat is rejected because it is not wired. Non-EP electricity is fixed at 0 as
//! required for the indicators (5.27).

use crate::annex_p::{
    area_electricity, assess_route, cold_forfait, heat_forfait, source_factors, AnnexPRoute,
    AreaElectricityGenerator, AreaElectricityResult, CollectiveHeatPumpSource, ScenarioFactors,
    SupplyFactors, SystemFunction, SystemResult,
};
use crate::annex_q::AnnexQSource;
use crate::bbl_requirements::{
    a0_check, check_mixed as bbl_check_mixed, A0Check, BblCheck, BblFunction, BblFunctionArea,
};
use crate::domestic_hot_water::{
    validate_hot_water, HotWaterAssessment, HotWaterContext, HotWaterSystem, SolarSpaceHeating,
};
use crate::final_energy_draft::DRAFT_SOURCE;
use crate::forfait_heat_pump_draft::TableSource;
use crate::forfait_heat_pump_monthly_draft::SourceSystem;
use crate::indicators_draft::{
    assess_indicators_draft, AnnualScenario, CalculationScope, IndicatorsDraftAssessment,
    IndicatorsDraftInput, ScenarioKind,
};
use crate::label_class::{
    indicative_label_class, indicative_label_class_mixed, renovation_standard, LabelFunction,
    LabelFunctionArea, LABEL_SOURCE,
};
use crate::lighting::{
    assess_zone_lighting, validate_lighting, LightingContext, ZoneLighting, ZoneLightingResult,
};
use crate::monthly_demand::{InternalGains, MonthlyDemandInput, UtilityLighting};
use crate::norm_versions::{self, NormVersion};
use crate::pv::{monthly_yield_kwh, validate_pv, PvSystem};
use crate::space_cooling::{
    assess_cooling, validate_cooling, CoolingAssessment, CoolingContext, CoolingGeneratorKind,
    CoolingSystem, CoolingZoneNeed, FreeCoolingSource,
};
use crate::space_heating_chain::{
    assess_space_heating_chain, combine_heating_systems, system_heat_pump, Generator,
    SpaceHeatingChainAssessment, SpaceHeatingChainInput,
};
use crate::tojuli::{assess_tojuli, ActiveCoolingEvidence, TojuliAssessment, TojuliOptions};
use crate::{input_fingerprint, KERNEL_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Chapter 5 choices the norm text leaves open, collected for the report
/// appendix (`interpretations::kernel_interpretations`).
pub const INTERPRETATIONS: &[&str] = &[
    "§5.5.3/5.20 energy per energy function: self-used on-site production (5.22) is shared over the functions in proportion to their electricity use; the norm fixes E_pr;EPus;el per carrier only. Export (5.10/5.13), the storage correction (5.14a) and renewable electricity (5.39a) stay building terms",
    "13.184/13.185 with 5.20a (p. 653, p. 89): the hot-water share of a combi or delivery set on the heating generator is E_W and carries no f_BACS; the generator's auxiliary energy stays with space heating",
    "declared internal gains (§7.5.3.1/7.5.3.2, p. 179–180; 7.21, p. 177): a flux within 0,01 W/m² of the table value, or of the table value plus the §5.4.2 q_L, gives no warning; any other value a non-blocking warning",
    "16.11–16.13: only CHP electricity of heating and hot-water systems counts as on-site production (without f_BACS); the electricity of a CHP driving absorption cooling (ε_chp;el) is reported only",
    "Omgevingsregeling art. 5.11 lid 4 and art. 5.12 lid 4: with area measures (EMG) a dwelling label uses the forfait scenario (EMGforf), a utility label the quality declarations; BENG 2/3 and the Bbl check use the declaration scenario",
    "5.3: when EPTot + EPrenTot ≤ 0 the renewable share is undefined (null) while EP2 stays defined; a negative EPTot giving RER > 100 % is kept literally with a warning",
    "§5.3.1 (p. 70): residential (Bbl 1a–1e) and utility functions are never area-weighted together, so a mixed bblFunctions list is refused; function lists must sum to A_g;tot within 0,5 % (or 0,5 m²)",
    "Bbl table 4.148A values are transcribed from the consolidated Bbl text (BWBR0041297, not among the licensed sources); every row, including the education BENG 1 base 190, matches the official versions 2026-01-01 and 2026-09-24",
];

/// Table 5.2 `f_P;del` / `f_P;pr;us` / `f_P;exp` for electricity.
pub const F_P_ELECTRICITY: f64 = 1.45;
/// Table 5.2 `f_P;del` for natural gas and fuel oil.
pub const F_P_GAS: f64 = 1.0;
pub const F_P_OIL: f64 = 1.0;
/// Table 5.2: external heat without a quality declaration (annex P).
pub const F_P_DISTRICT_HEAT_FORFAIT: f64 = 0.9;
/// Table 5.2: biomass appliances of at most 500 kW meeting annex R (bmB).
pub const F_P_BIOMASS_B: f64 = 0.5;
/// Table 5.4: renewable factor for bmB.
pub const F_PREN_BIOMASS_B: f64 = 0.5;
/// Table 5.4.
pub const F_PREN_RENELECT: f64 = 1.45;
/// 5.14a: policy factor on the stored renewable electricity.
pub const STORAGE_CORRECTION_FACTOR: f64 = 0.05;
/// 5.14a: minimum building-bound storage capacity for `f_BAT;cor = 1`, kWh.
pub const STORAGE_MIN_CAPACITY_KWH: f64 = 5.0;
/// Table 5.3 `K_CO2` in kg CO2eq/kWh (reference date January 2025).
pub const K_CO2_ELECTRICITY: f64 = 0.268;
pub const K_CO2_GAS: f64 = 0.218;
pub const K_CO2_OIL: f64 = 0.326;
/// Table 5.3: bmB = 0,5 × 0,104.
pub const K_CO2_BIOMASS_B: f64 = 0.5 * 0.104;
/// Table 5.3: external heat without an annex P declaration.
pub const K_CO2_DISTRICT_HEAT_FORFAIT: f64 = 0.09;
/// Table 5.4: ambient cold.
pub const F_PREN_RENCOLD: f64 = 1.0;
pub const F_PREN_RENHEAT: f64 = 1.0;
/// Table 5.2: external cold without an annex P declaration, `f_P;del;el / 3`.
pub const F_P_DISTRICT_COLD_FORFAIT: f64 = F_P_ELECTRICITY / 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Carrier {
    El,
    Gas,
    Oil,
}

impl Carrier {
    fn primary_factor(self) -> f64 {
        match self {
            Self::El => F_P_ELECTRICITY,
            Self::Gas => F_P_GAS,
            Self::Oil => F_P_OIL,
        }
    }

    /// Table 5.3 of the active edition (2024 p. 94–95, 2025+C1 p. 96–98).
    fn co2_factor(self) -> f64 {
        let profile = norm_versions::profile();
        match self {
            Self::El => profile.k_co2_electricity,
            Self::Gas => profile.k_co2_gas,
            Self::Oil => profile.k_co2_oil,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::El => "el",
            Self::Gas => "gas",
            Self::Oil => "oil",
        }
    }
}

/// Energy functions of 5.20/5.21 other than the modelled space heating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    DomesticHotWater,
    DomesticHotWaterAuxiliary,
    VentilationFans,
    SpaceCooling,
    SpaceCoolingAuxiliary,
    Lighting,
    PvAuxiliary,
    /// `E_hum;ci` of 5.20 (steam humidifiers, 12.3); not BACS-corrected.
    Humidification,
}

impl Service {
    /// `f_BACS` applies to cooling and its auxiliary energy (5.20/5.21).
    fn bacs_weighted(self) -> bool {
        matches!(self, Self::SpaceCooling | Self::SpaceCoolingAuxiliary)
    }

    fn electric_only(self) -> bool {
        !matches!(
            self,
            Self::DomesticHotWater | Self::SpaceCooling | Self::Humidification
        )
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredUse {
    pub id: String,
    pub service: Service,
    pub carrier: Carrier,
    pub monthly_kwh: Vec<f64>,
    pub source_reference: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredRenewableHeat {
    pub id: String,
    /// Ambient heat of a hot-water heat pump (5.35/5.36) determined elsewhere.
    pub monthly_kwh: Vec<f64>,
    pub source_reference: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OnSiteProduction {
    pub id: String,
    pub kind: ProductionKind,
    /// `E_pr;el;gi` per month from chapter 16, kWh.
    pub monthly_kwh: Vec<f64>,
    pub source_reference: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductionKind {
    Pv,
    Pvt,
    Wind,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HeatPumpRenewableEvidence {
    /// 5.31 requires a source temperature below 20 °C.
    pub source_below_20_c: bool,
    /// Exhaust-air sources are not renewable without a declaration (5.32).
    pub exhaust_air_source: bool,
    pub source_reference: String,
    /// Source of both outdoor air and exhaust air: table 9.27 footnote c
    /// uses the outdoor-air row; 5.32 counts only the outdoor-air share.
    #[serde(default)]
    pub combined_outdoor_and_exhaust_air: bool,
    /// `f_H;buitenlucht` from a quality declaration; absent means 0 (5.32).
    #[serde(default)]
    pub outdoor_air_heat_fraction: Option<f64>,
    #[serde(default)]
    pub outdoor_air_fraction_reference: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnergyStorage {
    /// Building-bound electrical storage behind the meter (plug-in batteries
    /// do not count), kWh.
    pub building_bound_electrical_kwh: f64,
    /// Building-bound thermal storage, kWh.
    pub building_bound_thermal_kwh: f64,
    pub source_reference: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildingPerformanceInput {
    /// Edition of NTA 8800 to calculate with; default 2025+C1:2026, the only
    /// registrable one. Left out of the serialized input (and with it the
    /// fingerprint) when it is the default.
    #[serde(default, skip_serializing_if = "NormVersion::is_default")]
    pub norm_version: NormVersion,
    pub calculation_scope: CalculationScope,
    pub total_usable_floor_area_m2: f64,
    pub area_source_reference: String,
    pub space_heating: SpaceHeatingChainInput,
    /// Further heating systems of the building (§9.2, 5.20), each a chain with
    /// its own generator(s), emission, distribution and zones. A zone belongs
    /// to exactly one heating system.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_heating_systems: Vec<SpaceHeatingChainInput>,
    /// Required when the generator is a heat pump.
    #[serde(default)]
    pub heat_pump_renewable: Option<HeatPumpRenewableEvidence>,
    /// `f_BACS` (5.5.8): 1,0, or 1,05 for utility buildings, with source.
    pub bacs_factor: f64,
    pub bacs_source_reference: String,
    pub use_inventory_complete: bool,
    pub declared_uses: Vec<DeclaredUse>,
    #[serde(default)]
    pub declared_renewable_heat: Vec<DeclaredRenewableHeat>,
    pub production_inventory_complete: bool,
    pub on_site_production: Vec<OnSiteProduction>,
    /// PV systems calculated here with 16.2/16.3.
    #[serde(default)]
    pub pv_systems: Vec<PvSystem>,
    /// Use function for the indicative label table (annex X); residential
    /// buildings use annex IX and may omit it.
    #[serde(default)]
    pub label_function: Option<LabelFunction>,
    /// §5.3.1: use functions of an existing utility building with their
    /// areas, for area-weighted label class bounds and the table 5.7
    /// renovatiestandaard; replaces `labelFunction` when not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub label_functions: Vec<LabelFunctionArea>,
    /// Construction year, for the Standaard voor woningisolatie (§5.3.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub construction_year: Option<u32>,
    /// §5.5.7: building-bound appliances burning fossil fuel that were
    /// left out of the calculation by simplification (they still count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fossil_appliances_outside_calculation: Option<bool>,
    /// Annex AB table AB.2/AB.3 footnote g: delivery temperature of external
    /// heat; unknown means ≥ 60 °C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zeb_heat_delivery_temperature: Option<ZebHeatTemperature>,
    /// §5.7.1: an active cooling system with demonstrated capacity; then
    /// TOjuli = 0.
    #[serde(default)]
    pub active_cooling: Option<ActiveCoolingEvidence>,
    /// Permit application after 29 May 2026: the A0 designation may apply.
    #[serde(default, rename = "permitApplicationAfter20260529")]
    pub permit_application_after_2026_05_29: bool,
    /// Row of Bbl table 4.148A for the requirement check.
    #[serde(default)]
    pub bbl_function: Option<BblFunction>,
    /// Several use functions of different kinds (Bbl art. 4.149 lid 2);
    /// replaces `bblFunction` when not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bbl_functions: Vec<BblFunctionArea>,
    /// Loss area `A_ls` in m² for the `A_ls/A_g` ratio of table 4.148A.
    #[serde(default)]
    pub loss_area_m2: Option<f64>,
    #[serde(default)]
    pub loss_area_source_reference: Option<String>,
    /// Space cooling calculated here (chapter 10), one system serving every
    /// calculation zone.
    #[serde(default)]
    pub cooling: Option<CoolingSystem>,
    /// §10.2: several cooling systems, each serving the listed calculation
    /// zones; exclusive with `cooling`. Zones that no system serves are not
    /// cooled (no cooling energy, no active cooling for TOjuli).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cooling_systems: Vec<ServedCoolingSystem>,
    /// Utility lighting per calculation zone (chapter 14); dwellings have
    /// `W_L = 0` and leave this empty.
    #[serde(default)]
    pub lighting: Vec<ZoneLighting>,
    /// Domestic hot water calculated here (chapter 13).
    #[serde(default)]
    pub hot_water: Option<HotWaterSystem>,
    /// §13.2.4: further hot-water systems of the building. Dwellings split
    /// the need by their connected taps (13.19a); utility systems by the
    /// areas of their own `need` (13.20).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_hot_water_systems: Vec<HotWaterSystem>,
    /// §13.7 solar systems for space heating only (SHS) that are not part
    /// of the hot-water system.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub space_heating_solar: Vec<crate::solar_thermal::SolarWaterHeater>,
    /// Maatwerkadvies only (ISSO 82.2/75.2 table 2.2, Q_W;nd;spec): the
    /// actual annual hot-water need. Never part of a label calculation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_water_need_fit: Option<HotWaterNeedFit>,
    /// Confirms the demand input uses the fixed C1 ventilation system of
    /// §5.4.3 and the fixed internal loads of §5.4.2; only then the need
    /// indicator is shown.
    pub demand_uses_fixed_c1_ventilation: bool,
    /// On-site electrical or thermal storage present (5.14a).
    pub battery_storage_present: bool,
    /// Capacities for `f_BAT;cor`; required when storage is present.
    #[serde(default)]
    pub storage: Option<EnergyStorage>,
    /// External heat, hot-water and cold supply (§5.8, annex P).
    #[serde(default)]
    pub external_supply: ExternalSupply,
}

/// Annex P values per external supply carrier; absent means the forfait
/// values of tables 5.2–5.4.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalSupply {
    /// Carrier dh: external heat for space heating.
    #[serde(default)]
    pub heating: Option<AnnexPRoute>,
    /// Carrier dw: external heat for hot water.
    #[serde(default)]
    pub hot_water: Option<AnnexPRoute>,
    /// Carrier dc: external cold.
    #[serde(default)]
    pub cooling: Option<AnnexPRoute>,
    /// Collective heat-pump source (9.6.8.1.1.2.3).
    #[serde(default)]
    pub collective_heat_pump_source: Option<CollectiveHeatPumpSource>,
    /// P.7: electricity produced in the area with a direct physical
    /// connection to the users (reported as P.71).
    #[serde(default)]
    pub area_electricity: Vec<AreaElectricityGenerator>,
}

/// Factors per external carrier for one scenario.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CarrierFactors {
    pub district_heat: SupplyFactors,
    pub district_hot_water: SupplyFactors,
    pub district_cold: SupplyFactors,
    pub heat_pump_source: Option<SupplyFactors>,
    /// f_prac of 9.84 (dh), 13.152 (dw) and f_prpr of 10.78 (dc): 1 for
    /// the forfait factor or measured-only annex P values, 0,95 for
    /// calculated annex P values.
    pub practice_heat: f64,
    pub practice_hot_water: f64,
    pub practice_cold: f64,
}

/// Tables 5.2–5.4 without a declaration, in the active edition.
fn forfait_factors() -> CarrierFactors {
    CarrierFactors {
        district_heat: heat_forfait(),
        district_hot_water: heat_forfait(),
        district_cold: cold_forfait(),
        heat_pump_source: None,
        practice_heat: 1.0,
        practice_hot_water: 1.0,
        practice_cold: 1.0,
    }
}

/// 9.84 / 13.152 / 10.78: 1,0 for the forfait factor (no route) or an annex
/// P route on measured values only, 0,95 for calculated values. A quality
/// declaration counts as calculated unless it states measured values only.
fn external_practice_factor(route: Option<&AnnexPRoute>) -> f64 {
    match route {
        None | Some(AnnexPRoute::Measured(_)) => 1.0,
        Some(AnnexPRoute::Declared { measured_only, .. }) if *measured_only => 1.0,
        Some(_) => 0.95,
    }
}

/// Resolved annex P values and the EMGforf scenario.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSupplyResult {
    /// Factors of the main calculation (EMGverklaring when declared).
    pub declared: CarrierFactors,
    /// Factors of the EMGforf calculation.
    pub forfait: CarrierFactors,
    pub quality_declaration_used: bool,
    pub heating: Option<SystemResult>,
    pub hot_water: Option<SystemResult>,
    pub cooling: Option<SystemResult>,
    pub heat_pump_source: Option<SystemResult>,
    /// P.71 for the area electricity, when given.
    pub area_electricity: Option<AreaElectricityResult>,
    /// EP_Tot and EP_ren of the EMGforf calculation, kWh.
    pub forfait_primary_fossil_kwh: Option<f64>,
    pub forfait_renewable_primary_kwh: Option<f64>,
    pub forfait_co2_kg: Option<f64>,
}

fn resolve_external(
    input: &BuildingPerformanceInput,
    issues: &mut Vec<PerformanceIssue>,
) -> ExternalSupplyResult {
    let supply = &input.external_supply;
    let mut resolve = |route: &Option<AnnexPRoute>, function, path: &str| {
        route
            .as_ref()
            .and_then(|route| match assess_route(route, function, path) {
                Ok(result) => Some(result),
                Err(found) => {
                    issues.extend(found.into_iter().map(|item| issue(item.code, item.path)));
                    None
                }
            })
    };
    let heating = resolve(
        &supply.heating,
        SystemFunction::Heating,
        "externalSupply.heating",
    );
    let hot_water = resolve(
        &supply.hot_water,
        SystemFunction::HotWater,
        "externalSupply.hotWater",
    );
    let cooling = resolve(
        &supply.cooling,
        SystemFunction::Cooling,
        "externalSupply.cooling",
    );
    let mut source_result = None;
    let source: Option<ScenarioFactors> = match supply.collective_heat_pump_source.as_ref() {
        Some(source) => match source_factors(source, "externalSupply.collectiveHeatPumpSource") {
            Ok((factors, result)) => {
                source_result = result;
                Some(factors)
            }
            Err(found) => {
                issues.extend(found.into_iter().map(|item| issue(item.code, item.path)));
                None
            }
        },
        // NTA 8800:2024 9.6.3.1.3 (p. 323): without a declaration the
        // source heat takes table 5.2 (p. 93) for external heat.
        None if norm_versions::profile()
            .heat_pump_source_route
            .books_table_sources() =>
        {
            Some(ScenarioFactors {
                declared: heat_forfait(),
                forfait: heat_forfait(),
            })
        }
        None => None,
    };
    let declared = CarrierFactors {
        district_heat: heating.as_ref().map_or(heat_forfait(), |item| item.factors),
        district_hot_water: hot_water
            .as_ref()
            .map_or(heat_forfait(), |item| item.factors),
        district_cold: cooling.as_ref().map_or(cold_forfait(), |item| item.factors),
        heat_pump_source: source.map(|item| item.declared),
        practice_heat: external_practice_factor(heating.as_ref().and(supply.heating.as_ref())),
        practice_hot_water: external_practice_factor(
            hot_water.as_ref().and(supply.hot_water.as_ref()),
        ),
        practice_cold: external_practice_factor(cooling.as_ref().and(supply.cooling.as_ref())),
    };
    let forfait = CarrierFactors {
        heat_pump_source: source.map(|item| item.forfait),
        ..forfait_factors()
    };
    let area = if supply.area_electricity.is_empty() {
        None
    } else {
        match area_electricity(&supply.area_electricity, "externalSupply.areaElectricity") {
            Ok(result) => Some(result),
            Err(found) => {
                issues.extend(found.into_iter().map(|item| issue(item.code, item.path)));
                None
            }
        }
    };
    ExternalSupplyResult {
        declared,
        forfait,
        quality_declaration_used: supply.heating.is_some()
            || supply.hot_water.is_some()
            || supply.cooling.is_some()
            || supply
                .collective_heat_pump_source
                .as_ref()
                .is_some_and(|source| source.annex_p.is_some()),
        heating,
        hot_water,
        cooling,
        heat_pump_source: source_result,
        area_electricity: area,
        forfait_primary_fossil_kwh: None,
        forfait_renewable_primary_kwh: None,
        forfait_co2_kg: None,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CarrierMonth {
    pub carrier: &'static str,
    pub month: u8,
    pub used_kwh: f64,
    pub delivered_kwh: f64,
}

/// Chapter 5 indicators reported on the label and in the record.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterFiveIndicators {
    /// 5.3a E_H;nd (actual ventilation, without recoverable losses),
    /// kWh/m² per year, rounded up to 0,01.
    pub heating_need_kwh_per_m2: f64,
    /// 5.3d E_C;nd, rounded up to 0,01.
    pub cooling_need_kwh_per_m2: f64,
    /// 5.3g E_H+C;nd.
    pub heating_and_cooling_need_kwh_per_m2: f64,
    /// §5.3.2 Standaard voor woningisolatie (dwellings with a known
    /// construction year and loss area), rounded to a whole number.
    pub standard_insulation_kwh_per_m2: Option<f64>,
    /// §5.3.2 with the values "na 1945", whatever the construction year.
    /// The renovation passport measures step 1 against this standard
    /// unless the pre-war standard is motivated (ISSO 82.2 §1.10.2 p. 22,
    /// §4.4.2 p. 75).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard_insulation_post_1945_kwh_per_m2: Option<f64>,
    pub meets_standard_insulation: Option<bool>,
    /// §5.3.1.3 EwePrenTot, rounded down to 0,01 (EMGverklaring when a
    /// quality declaration is used).
    pub renewable_indicator_kwh_per_m2: f64,
    /// §5.3.1.3 EwePrenTot;EMGforf, reported next to it with a quality
    /// declaration.
    pub renewable_indicator_forfait_kwh_per_m2: Option<f64>,
    /// 5.3h EweFinal, rounded up to 0,01.
    pub final_energy_kwh_per_m2: f64,
    /// 5.3i EweFinal;EED, rounded up to 0,01.
    pub final_energy_eed_kwh_per_m2: f64,
    /// 5.17a/5.17b delivered electricity.
    pub delivered_electricity_kwh: f64,
    pub delivered_electricity_kwh_per_m2: f64,
    /// 5.18a/5.18b external heat and cold, GJ.
    pub delivered_external_gj: f64,
    pub delivered_external_gj_per_m2: f64,
    /// 5.19a/5.19b other carriers in natural gas equivalents, m³aeq.
    pub delivered_other_m3_aeq: f64,
    pub delivered_other_m3_aeq_per_m2: f64,
    /// 5.39a–h.
    pub renewable_by_carrier: RenewableByCarrier,
    /// §5.5.7 locally carbon-emission free: no gas or oil used by
    /// building-bound systems, including appliances outside the
    /// calculation. `None` when that has not been stated.
    pub locally_carbon_free: Option<bool>,
    /// §5.3.1.2 table 5.7 for utility buildings, rounded to 0,01.
    pub renovation_standard_kwh_per_m2: Option<f64>,
    pub meets_renovation_standard: Option<bool>,
}

/// Σ N_woon over the zones, `None` without residential internal gains.
fn dwelling_count(input: &BuildingPerformanceInput) -> Option<u32> {
    // Σ N_woon;zi (6.2b gives fractions that add up to N_woon).
    let mut total: Option<f64> = None;
    for zone in input.zone_inputs().into_iter() {
        if let Some(dwellings) = zone.internal_gains.zone_dwellings() {
            total = Some(total.unwrap_or(0.0) + dwellings);
        }
    }
    total.map(|value| value.round().max(0.0) as u32)
}

/// §5.3.2: Standaard voor woningisolatie, kWh/m² per year.
pub fn standard_insulation(
    apartment_building: bool,
    construction_year: u32,
    loss_area_m2: f64,
    usable_area_m2: f64,
) -> Option<f64> {
    use rust_decimal::{Decimal, RoundingStrategy};
    if !(loss_area_m2.is_finite() && usable_area_m2.is_finite())
        || loss_area_m2 <= 0.0
        || usable_area_m2 <= 0.0
    {
        return None;
    }
    let (base, slope) = match (apartment_building, construction_year <= 1945) {
        (false, true) => (60, 105),
        (false, false) => (43, 40),
        (true, true) => (95, 70),
        (true, false) => (45, 45),
    };
    // Decimal arithmetic so that an exact half rounds up.
    let ratio = crate::final_energy_draft::decimal(loss_area_m2)?
        .checked_div(crate::final_energy_draft::decimal(usable_area_m2)?)?;
    let value = if ratio < Decimal::ONE {
        Decimal::from(base)
    } else {
        Decimal::from(base) + Decimal::from(slope) * (ratio - Decimal::ONE)
    };
    // "Rekenkundig afronden op een geheel getal".
    use rust_decimal::prelude::ToPrimitive;
    value
        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
        .to_f64()
}

/// Annex AB footnote g: ϑ_aflever;warmte of external heat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZebHeatTemperature {
    AtLeast60,
    From40To60,
    From20To40,
}

impl ZebHeatTemperature {
    /// Table AB.2 f_P,ZEB;weeg;dh/dw.
    fn primary_weight(self) -> f64 {
        match self {
            Self::AtLeast60 => 0.45,
            Self::From40To60 => 0.29,
            Self::From20To40 => 0.14,
        }
    }
    /// Table AB.3 K_CO2;ZEB;del;dh/dw, kg/kWh.
    fn co2(self) -> f64 {
        match self {
            Self::AtLeast60 => 0.09,
            Self::From40To60 => 0.072,
            Self::From20To40 => 0.055,
        }
    }
}

/// Table AB.1 f_du;el,ren: dwellings, education, other utility.
const ZEB_DIRECT_USE: [[f64; 12]; 3] = [
    [
        0.75, 0.75, 0.5, 0.25, 0.25, 0.15, 0.15, 0.15, 0.25, 0.50, 0.75, 0.75,
    ],
    [
        0.55, 0.55, 0.35, 0.20, 0.20, 0.15, 0.01, 0.01, 0.20, 0.35, 0.55, 0.55,
    ],
    [
        0.55, 0.55, 0.35, 0.20, 0.20, 0.15, 0.15, 0.15, 0.20, 0.35, 0.55, 0.55,
    ],
];

/// Table AB.1 f_du;el,ren per month; for several use functions weighted by
/// usable area (text under table AB.1). The Bbl function list decides when
/// given, otherwise the zones' usage functions.
fn zeb_direct_use_fraction(input: &BuildingPerformanceInput) -> [f64; 12] {
    use crate::bbl_requirements::BblFunction as B;
    // (dwellings, education, other) areas.
    let mut areas = [0.0_f64; 3];
    if !input.bbl_functions.is_empty() {
        for part in &input.bbl_functions {
            let column = match part.function {
                // Table 6.1 (p. 136): 'andere logiesfunctie' (holiday home)
                // counts as Woningbouw, the first column of table AB.1.
                B::ResidentialBuilding
                | B::OtherResidential
                | B::Caravan
                | B::FloatingBuildingAfter2018Berth
                | B::FloatingBuildingOtherBerth
                | B::OtherLodging => 0,
                B::Education => 1,
                _ => 2,
            };
            areas[column] += part.area_m2.max(0.0);
        }
    } else if matches!(input.calculation_scope, CalculationScope::Residential) {
        areas[0] = 1.0;
    } else {
        for zone in input.zone_inputs().into_iter() {
            let column = match zone.usage_function {
                crate::monthly_demand::UsageFunction::Residential => 0,
                crate::monthly_demand::UsageFunction::Education => 1,
                _ => 2,
            };
            areas[column] += zone.usable_floor_area_m2.max(0.0);
        }
        if areas.iter().sum::<f64>() <= 0.0 {
            let column = if input.label_function == Some(LabelFunction::Education) {
                1
            } else {
                2
            };
            areas[column] = 1.0;
        }
    }
    let total: f64 = areas.iter().sum();
    std::array::from_fn(|month| {
        (0..3)
            .map(|column| areas[column] / total * ZEB_DIRECT_USE[column][month])
            .sum()
    })
}

/// Annex AB monthly terms: (E_P,ZEB;Tot, m_CO2;ZEB) in kWh and kg.
#[allow(clippy::too_many_arguments)]
fn zeb_month(
    f_du: f64,
    battery: bool,
    used_el: f64,
    renewable_el: f64,
    chp_el: f64,
    fuels: f64,
    oil: f64,
    biomass: f64,
    heat: f64,
    heat_temperature: ZebHeatTemperature,
    cold: f64,
    source_heat: f64,
) -> (f64, f64) {
    // AB.65, AB.67, AB.68.
    let direct_ren = (f_du * renewable_el)
        .max(0.3 * used_el)
        .min(used_el)
        .min(renewable_el);
    // AB.70–AB.73 with η_BAT 0,85.
    let battery_in = if battery {
        (0.3 * renewable_el)
            .min(used_el - direct_ren)
            .min(renewable_el - direct_ren)
            .max(0.0)
    } else {
        0.0
    };
    let battery_out = 0.85 * battery_in;
    // AB.66, AB.69.
    let direct_nren = (0.5 * chp_el).min((used_el - direct_ren - battery_out).max(0.0));
    // AB.15, AB.61, AB.62.
    let delivered_el = (used_el - direct_ren - direct_nren - battery_out).max(0.0);
    let exported_ren = (renewable_el - direct_ren - battery_in).max(0.0);
    // AB.10–AB.14 with table AB.2 (exported CHP electricity weighs 0).
    let primary = delivered_el * 1.35
        + fuels
        + oil
        + biomass
        + heat * heat_temperature.primary_weight()
        + (cold + source_heat) * 0.04
        - exported_ren;
    // AB.3 with table AB.3.
    let co2 = delivered_el * 0.268
        + fuels * 0.218
        + oil * 0.326
        + biomass * 0.104
        + heat * heat_temperature.co2()
        + cold * 0.027
        + source_heat * 0.012
        - exported_ren * 0.268 / 1.35;
    (primary, co2)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalEnergyCarrier {
    pub carrier: &'static str,
    pub annual_kwh: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElectricityBalanceMonth {
    pub month: u8,
    pub used_kwh: f64,
    /// Own production, renewable plus CHP (5.10/5.13).
    pub produced_kwh: f64,
    /// Renewable own production only (5.14a/5.14b): CHP electricity is
    /// own production but not renewable. Label element h (Omgevingsregeling
    /// art. 5.13a lid 1 onder h) uses this value.
    pub produced_renewable_kwh: f64,
    pub self_used_kwh: f64,
    pub exported_kwh: f64,
}

/// Chapter 16 yield of one PV system.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PvSystemYield {
    pub id: String,
    pub monthly_kwh: [f64; 12],
    pub annual_kwh: f64,
}

/// Energy functions of 5.20 for the per-service breakdown (§5.5.3, p. 89):
/// E_H;corr, E_hum, E_V, E_L, E_C;corr, E_W, W_aux;tot (5.21) and
/// Q_HD;hp;in;bron. E_dhum is part of cooling (its value is 0).
pub const ENERGY_FUNCTIONS: [&str; 8] = [
    "heating",
    "humidification",
    "ventilation",
    "lighting",
    "cooling",
    "hotWater",
    "auxiliary",
    "heatPumpSource",
];

/// Carriers of 5.20 in the order of the breakdown.
pub const BREAKDOWN_CARRIERS: [&str; 7] = ["el", "gas", "oil", "bm", "dh", "dw", "dc"];

const F_HEATING: usize = 0;
const F_HUMIDIFICATION: usize = 1;
const F_VENTILATION: usize = 2;
const F_LIGHTING: usize = 3;
const F_COOLING: usize = 4;
const F_HOT_WATER: usize = 5;
const F_AUXILIARY: usize = 6;
const F_SOURCE: usize = 7;
const C_EL: usize = 0;
const C_GAS: usize = 1;
const C_OIL: usize = 2;
const C_BM: usize = 3;
const C_DH: usize = 4;
const C_DW: usize = 5;
const C_DC: usize = 6;

/// One energy function and carrier in one month.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEnergyMonth {
    pub service: &'static str,
    pub carrier: &'static str,
    pub month: u8,
    /// Part of E_EPus;ci (5.20) for this function, kWh.
    pub used_kwh: f64,
    /// Part of E_EPdel;ci (5.15/5.16). For electricity the self-used own
    /// production (5.22) is shared over the functions in proportion to
    /// their use (interpretation: the norm sets it per carrier only).
    pub delivered_kwh: f64,
    /// Delivered energy times f_P;del;ci (tables 5.2/5.3 or annex P), kWh.
    pub primary_fossil_kwh: f64,
}

/// Renewable primary energy of one function in one month (5.29/5.39).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRenewableMonth {
    pub service: &'static str,
    pub month: u8,
    pub renewable_primary_kwh: f64,
}

/// Building-level terms of chapter 5 that belong to no energy function.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildingEnergyAdjustmentMonth {
    pub month: u8,
    /// 5.10/5.13: E_exp;el × f_P;exp;el, subtracted from EPTot, kWh.
    pub exported_electricity_credit_kwh: f64,
    /// 5.14a: E_P;BAT,out, subtracted from EPTot, kWh.
    pub storage_correction_kwh: f64,
    /// 5.39a: renewable electricity produced on the plot × f_Pren, kWh.
    pub renewable_electricity_kwh: f64,
}

/// Annual totals of one energy function and carrier.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEnergyAnnual {
    pub service: &'static str,
    pub carrier: &'static str,
    pub used_kwh: f64,
    pub delivered_kwh: f64,
    pub primary_fossil_kwh: f64,
}

/// §5.5.3 energy per energy function and carrier. Σ months per carrier
/// equals `carriers`; Σ primary fossil minus the adjustments equals the
/// annual EPTot; Σ renewable plus the renewable electricity equals EPrenTot.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEnergyBreakdown {
    pub months: Vec<ServiceEnergyMonth>,
    pub renewable: Vec<ServiceRenewableMonth>,
    pub adjustments: Vec<BuildingEnergyAdjustmentMonth>,
    pub annual: Vec<ServiceEnergyAnnual>,
}

impl ServiceEnergyBreakdown {
    fn finish_annual(&mut self) {
        let mut annual: Vec<ServiceEnergyAnnual> = Vec::new();
        for row in &self.months {
            match annual
                .iter_mut()
                .find(|item| item.service == row.service && item.carrier == row.carrier)
            {
                Some(item) => {
                    item.used_kwh += row.used_kwh;
                    item.delivered_kwh += row.delivered_kwh;
                    item.primary_fossil_kwh += row.primary_fossil_kwh;
                }
                None => annual.push(ServiceEnergyAnnual {
                    service: row.service,
                    carrier: row.carrier,
                    used_kwh: row.used_kwh,
                    delivered_kwh: row.delivered_kwh,
                    primary_fossil_kwh: row.primary_fossil_kwh,
                }),
            }
        }
        self.annual = annual;
    }
}

/// Per-month accumulator of the breakdown.
#[derive(Default)]
struct ServiceMonth {
    used: [[f64; 7]; 8],
    /// Primary fossil of the non-electric carriers (their factors differ
    /// per class and supply); electricity follows from the delivered share.
    fossil: [[f64; 7]; 8],
    renewable: [f64; 8],
}

impl ServiceMonth {
    fn add(&mut self, function: usize, carrier: usize, used: f64, primary_factor: f64) {
        self.used[function][carrier] += used;
        self.fossil[function][carrier] += used * primary_factor;
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerformanceIssue {
    pub code: &'static str,
    pub path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildingPerformanceAssessment {
    pub status: &'static str,
    pub scope: &'static str,
    pub chapter_5_source: &'static str,
    pub target_norm_version: &'static str,
    /// Edition the result was calculated with.
    pub norm_version: NormVersion,
    /// Only a 2025+C1:2026 result may be used for a label or registration.
    pub registration_eligible: bool,
    pub kernel_version: &'static str,
    pub input_fingerprint: String,
    pub final_edition_verified: bool,
    pub reference_verified: bool,
    pub attest_status: &'static str,
    pub label_available: bool,
    pub carriers: Vec<CarrierMonth>,
    /// §5.5.3/5.20: the carriers split per energy function.
    pub energy_by_service: ServiceEnergyBreakdown,
    pub electricity_balance: Vec<ElectricityBalanceMonth>,
    pub annual_primary_fossil_kwh: Option<f64>,
    pub annual_renewable_primary_kwh: Option<f64>,
    pub annual_heat_pump_ambient_heat_kwh: Option<f64>,
    pub annual_heating_and_cooling_need_kwh: Option<f64>,
    /// 5.14a `E_P;BAT,out;tot` summed over the year, kWh.
    pub annual_storage_correction_kwh: Option<f64>,
    /// §5.5.6.1 operational emission `m_CO2`, kg CO2eq per year.
    pub annual_co2_kg: Option<f64>,
    /// 5.57/5.58: final energy `E_Final` per carrier (Σ E_EPus;ci), kWh.
    pub final_energy_by_carrier: Vec<FinalEnergyCarrier>,
    /// Annex AB (informative) E_P,ZEB;Tot;an, kWh.
    pub annual_zeb_primary_total_kwh: Option<f64>,
    /// AB.1 EweP,ZEB;Tot, kWh/m², rounded up to 0,01.
    pub zeb_primary_total_indicator_kwh_per_m2: Option<f64>,
    /// AB.3 m_CO2;ZEB, kg CO2eq per year.
    pub annual_zeb_co2_kg: Option<f64>,
    /// 5.57 `E_Final`, kWh; own electricity production is not netted.
    pub annual_final_energy_kwh: Option<f64>,
    /// 5.60 `E_Final;EED`: `E_Final` plus the solar thermal yields
    /// Q_H;ren;sol,prac and Q_W;ren;sol,prac, kWh.
    pub annual_final_energy_eed_kwh: Option<f64>,
    /// `m_CO2;spec = m_CO2 / A_g`, kg CO2eq/m².
    pub co2_kg_per_m2: Option<f64>,
    /// Chapter 5 label and record indicators (5.3a–i, 5.17–5.19, 5.39a–h,
    /// 5.5.7, table 5.7).
    pub chapter5: Option<ChapterFiveIndicators>,
    /// BENG 1, only with confirmed C1 ventilation.
    pub need_indicator_kwh_per_m2_year: Option<f64>,
    /// BENG 2.
    pub primary_fossil_indicator_kwh_per_m2_year: Option<f64>,
    /// BENG 3.
    pub renewable_share_percent: Option<f64>,
    /// EP2 of the label scenario: EMGforf for a dwelling with area
    /// measures (Omgevingsregeling art. 5.11 lid 4), otherwise BENG 2.
    pub label_primary_fossil_indicator_kwh_per_m2_year: Option<f64>,
    /// RER of the label scenario; `None` when undefined.
    pub label_renewable_share_percent: Option<f64>,
    /// Class from annex IX/X for the rounded label EP2; not a registered label.
    pub indicative_label_class: Option<&'static str>,
    pub label_source: &'static str,
    /// TOjuli per zone and orientation (§5.7); requires the component route.
    pub tojuli: Vec<TojuliAssessment>,
    /// Highest TOjuli over all zones and orientations.
    pub tojuli_max_k: Option<f64>,
    pub tojuli_meets_bbl_limit: Option<bool>,
    /// Bbl 4.149 check; only with a function and a loss area.
    pub bbl_check: Option<BblCheck>,
    /// A0 designation check; only with a Bbl check and a qualifying permit date.
    pub a0_check: Option<A0Check>,
    pub space_heating: SpaceHeatingChainAssessment,
    /// Chapter 13, when calculated (generators, solar systems).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hot_water: Option<HotWaterAssessment>,
    /// 13.184: the part of the space-heating carriers used for hot water
    /// made by the heating system (13.8.4.9.3); reported only, the totals
    /// already contain it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hot_water_from_heating: Vec<HotWaterFromHeatingMonth>,
    /// Standalone space-heating solar systems (`spaceHeatingSolar`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standalone_solar: Option<crate::domestic_hot_water::StandaloneSolarHeating>,
    /// Chapter 14 per zone, with the 7.28 internal gain for chapter 7.
    pub lighting: Vec<ZoneLightingResult>,
    /// Chapter 10, when the building is cooled (`systems` per cooling
    /// system with several).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooling: Option<CoolingAssessment>,
    /// Chapter 16 E_pr;el per PV system (16.2–16.4), kWh.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pv_systems: Vec<PvSystemYield>,
    pub indicators: Option<IndicatorsDraftAssessment>,
    /// Factors of the external supply and the EMGforf totals (§5.8).
    pub external_supply: Option<ExternalSupplyResult>,
    pub issues: Vec<PerformanceIssue>,
    /// Non-blocking findings: the result follows the norm, but an input or
    /// a literal formula gives an implausible value worth checking.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<PerformanceIssue>,
}

/// Annual η_W;dis (13.25) below which circulation defaults are flagged.
pub const CIRCULATION_EFFICIENCY_WARNING: f64 = 0.2;

/// Monthly micro-CHP heat above full load (9.66) that is reported, kWh.
const CHP_EXCESS_WARNING_KWH: f64 = 0.5;

/// Warnings on the cooling and hot-water results (no effect on the result).
fn result_warnings(
    input: &BuildingPerformanceInput,
    heating: &SpaceHeatingChainAssessment,
    cooling: Option<&CoolingAssessment>,
    hot_water: Option<&HotWaterAssessment>,
) -> Vec<PerformanceIssue> {
    let mut warnings: Vec<PerformanceIssue> = cooling
        .map(|result| {
            result
                .warnings
                .iter()
                .map(|item| issue(item.code, format!("cooling.{}", item.path)))
                .collect()
        })
        .unwrap_or_default();
    // Chain warnings, e.g. an annex R declaration on a biomass installation
    // above 500 kW (tables 5.2/5.4: calculated as bmA).
    warnings.extend(
        heating
            .warnings
            .iter()
            .map(|item| issue(item.code, format!("spaceHeating.{}", item.path))),
    );
    // 9.66: micro-CHP heat above P_th;chp_100+sup_100·t earns no electricity
    // (16.15) and is booked as supplementary heat (interpretation).
    if heating
        .monthly
        .iter()
        .any(|month| month.chp_excess_kwh > CHP_EXCESS_WARNING_KWH)
    {
        warnings.push(issue(
            "micro_chp_capacity_exceeded",
            "spaceHeating.generator.method1",
        ));
    }
    if hot_water.is_some_and(|result| {
        result
            .months
            .iter()
            .any(|month| month.chp_excess_kwh > CHP_EXCESS_WARNING_KWH)
    }) {
        warnings.push(issue(
            "micro_chp_capacity_exceeded",
            "hotWater.generator.method1",
        ));
    }
    warnings.extend(pvt_warnings(input));
    // 13.134 applied as printed: Σ f_dis < 1 raises the solar yield of an
    // integrated-backup system tested as a whole.
    for (index, heater) in input
        .hot_water
        .iter()
        .chain(&input.additional_hot_water_systems)
        .flat_map(|system| system.solar.iter())
        .enumerate()
    {
        if crate::solar_thermal::tested_backup_distribution_below_one(heater) {
            warnings.push(issue(
                "solar_tested_backup_distribution_below_one",
                format!("hotWater.solar[{index}].method"),
            ));
        }
    }
    // 13.25 with the defaults of 13.31/table 13.4/13.29: correct per the
    // norm, but an extreme η_W;dis usually means the defaults do not
    // describe the installation.
    let defaulted = input
        .hot_water
        .iter()
        .chain(&input.additional_hot_water_systems)
        .filter_map(|system| system.circulation.as_ref())
        .any(|circulation| {
            circulation.length_m.is_none()
                || (circulation.outer_diameter_mm.is_none()
                    && circulation.declared_psi_w_per_mk.is_none())
        });
    if let (true, Some(result)) = (defaulted, hot_water) {
        let emission: f64 = result
            .months
            .iter()
            .map(|month| month.emission_input_kwh)
            .sum();
        let loss: f64 = result
            .months
            .iter()
            .map(|month| month.circulation_loss_kwh)
            .sum();
        if emission > 0.0 && emission / (emission + loss) < CIRCULATION_EFFICIENCY_WARNING {
            warnings.push(issue(
                "hot_water_circulation_defaults_low_efficiency",
                "hotWater.circulation",
            ));
        }
    }
    warnings.extend(declared_gain_warnings(input));
    for (index, zone) in input.lighting.iter().enumerate() {
        warnings.extend(
            crate::lighting::lighting_warnings(zone, &format!("lighting[{index}]"))
                .into_iter()
                .map(|item| issue(item.code, item.path)),
        );
    }
    warnings
}

/// Tolerance on a declared internal heat flux, W/m².
const DECLARED_GAIN_TOLERANCE_W_PER_M2: f64 = 0.01;

/// §7.5.3.1/7.5.3.2 (p. 179–180): q_Oc·f_τ and q_A are rekenwaarden of
/// tables 7.2/7.3 without an alternative, and 7.21 (p. 177) fixes the
/// residential gain. A declared flux is accepted (it may also carry the
/// 7.28 lighting and 7.29 hot-water terms), but one that matches neither
/// the table value nor the table value with the §5.4.2 q_L is reported.
/// The maatwerkadvies usage fit (annex Z) replaces the tables and is
/// not checked.
fn declared_gain_warnings(input: &BuildingPerformanceInput) -> Vec<PerformanceIssue> {
    use crate::monthly_demand::{function_profile, InternalGains, UsageFunction};
    let mut warnings = Vec::new();
    let zones = input
        .heating_systems()
        .into_iter()
        .enumerate()
        .flat_map(|(system, chain)| {
            let base = if system == 0 {
                "spaceHeating".to_string()
            } else {
                format!("additionalHeatingSystems[{}]", system - 1)
            };
            std::iter::once((format!("{base}.demand"), &chain.demand)).chain(
                chain
                    .additional_zones
                    .iter()
                    .enumerate()
                    .map(move |(index, zone)| {
                        (
                            format!("{base}.additionalZones[{index}].demand"),
                            &zone.demand,
                        )
                    }),
            )
        });
    for (zone_path, zone) in zones {
        let InternalGains::Declared {
            heat_flux_w_per_m2, ..
        } = &zone.internal_gains
        else {
            continue;
        };
        if zone.usage_fit.is_some() {
            continue;
        }
        let path = format!("{zone_path}.internalGains.heatFluxWPerM2");
        // 7.21 (p. 177) applies to residential functions, also when the
        // zone lists them as function areas.
        let residential = if zone.function_areas.is_empty() {
            zone.usage_function == UsageFunction::Residential
        } else {
            zone.function_areas
                .iter()
                .all(|item| item.function == UsageFunction::Residential)
        };
        if residential {
            warnings.push(issue("internal_gains_declared_residential", path));
            continue;
        }
        let profile = function_profile(zone);
        let table = profile.occupancy_appliance_w_per_m2;
        let with_lighting = table + profile.fixed_lighting_w_per_m2;
        let flux = *heat_flux_w_per_m2;
        if flux + DECLARED_GAIN_TOLERANCE_W_PER_M2 < table {
            warnings.push(issue("internal_gains_declared_below_table", path));
        } else if (flux - table).abs() > DECLARED_GAIN_TOLERANCE_W_PER_M2
            && (flux - with_lighting).abs() > DECLARED_GAIN_TOLERANCE_W_PER_M2
        {
            warnings.push(issue("internal_gains_declared_differs_from_table", path));
        }
    }
    warnings
}

/// §16.3 and 13.7.2.4: a PVT system has an electrical part (table 16.4 on
/// the PV system) and a thermal part (table 13.16 on the solar water
/// heater). The inputs carry no link, so the building is checked as a
/// whole: each part needs a counterpart with the same cover.
fn pvt_warnings(input: &BuildingPerformanceInput) -> Vec<PerformanceIssue> {
    use crate::pv::PvtCover as Electric;
    use crate::solar_thermal::PvtCover as Thermal;
    let electric: Vec<(usize, Electric)> = input
        .pv_systems
        .iter()
        .enumerate()
        .filter_map(|(index, system)| system.pvt.map(|cover| (index, cover)))
        .collect();
    let thermal: Vec<(usize, Thermal)> = input
        .hot_water
        .iter()
        .chain(&input.additional_hot_water_systems)
        .flat_map(|system| system.solar.iter())
        .enumerate()
        .filter_map(|(index, heater)| heater.pvt.map(|cover| (index, cover)))
        .collect();
    // Unglazed pairs with unglazed; a single glass cover with single
    // glazing or an NEN-EN-ISO 9806 test of the thermal part.
    let matches = |e: Electric, t: Thermal| match e {
        Electric::Unglazed => t == Thermal::Unglazed,
        Electric::Glazed { .. } => t != Thermal::Unglazed,
    };
    let mut warnings = Vec::new();
    for (index, cover) in &electric {
        let path = format!("pvSystems[{index}].pvt");
        if thermal.is_empty() {
            warnings.push(issue("pvt_without_thermal_part", path));
        } else if !thermal.iter().any(|(_, t)| matches(*cover, *t)) {
            warnings.push(issue("pvt_cover_inconsistent", path));
        }
    }
    for (index, cover) in &thermal {
        let path = format!("hotWater.solar[{index}].pvt");
        if electric.is_empty() {
            warnings.push(issue("pvt_without_electric_part", path));
        } else if !electric.iter().any(|(_, e)| matches(*e, *cover)) {
            warnings.push(issue("pvt_cover_inconsistent", path));
        }
    }
    warnings
}

fn issue(code: &'static str, path: impl Into<String>) -> PerformanceIssue {
    PerformanceIssue {
        code,
        path: path.into(),
    }
}

fn twelve_nonnegative(values: &[f64]) -> bool {
    values.len() == 12
        && values
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0)
}

/// A cooling system with the calculation zones it serves (§10.2).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServedCoolingSystem {
    /// `zoneId` of the calculation zones (monthly demand inputs).
    pub zone_ids: Vec<String>,
    pub system: CoolingSystem,
}

impl BuildingPerformanceInput {
    /// The cooling systems with the zone ids they serve (`None`: every zone).
    pub fn cooling_list(&self) -> Vec<(&CoolingSystem, Option<&[String]>)> {
        let mut list: Vec<(&CoolingSystem, Option<&[String]>)> =
            self.cooling.iter().map(|system| (system, None)).collect();
        list.extend(
            self.cooling_systems
                .iter()
                .map(|served| (&served.system, Some(served.zone_ids.as_slice()))),
        );
        list
    }

    /// Whether any cooling system is calculated.
    pub fn has_cooling(&self) -> bool {
        self.cooling.is_some() || !self.cooling_systems.is_empty()
    }

    /// Whether a calculated cooling system serves this zone.
    pub fn zone_cooled(&self, zone_id: &str) -> bool {
        self.cooling.is_some()
            || self
                .cooling_systems
                .iter()
                .any(|served| served.zone_ids.iter().any(|id| id == zone_id))
    }

    fn zone_ids(&self) -> Vec<&str> {
        self.zone_inputs()
            .into_iter()
            .map(|demand| demand.zone_id.as_str())
            .collect()
    }

    /// Every heating system: the main chain, then `additionalHeatingSystems`.
    pub fn heating_systems(&self) -> Vec<&SpaceHeatingChainInput> {
        std::iter::once(&self.space_heating)
            .chain(&self.additional_heating_systems)
            .collect()
    }

    /// Zone inputs of all heating systems, in the order of the combined
    /// chain result (`demand`, then `additionalZoneDemands`).
    pub fn zone_inputs(&self) -> Vec<&MonthlyDemandInput> {
        self.heating_systems()
            .into_iter()
            .flat_map(|chain| {
                std::iter::once(&chain.demand)
                    .chain(chain.additional_zones.iter().map(|zone| &zone.demand))
            })
            .collect()
    }
}

/// §5.7.1 system class against the calculated cooling generators.
/// Ids of the zones the active-cooling evidence covers (§10.2: the zones a
/// calculated system serves, or every zone with declared cooling).
fn actively_cooled_zone_ids(input: &BuildingPerformanceInput) -> Vec<&str> {
    input
        .zone_ids()
        .into_iter()
        .filter(|id| !input.has_cooling() || input.zone_cooled(id))
        .collect()
}

/// Annex AA is determined per cooled rekenzone (2025+C1 p. 1135). With more
/// than one cooled zone every calculation names its zone, once.
fn annex_aa_zone_issues(input: &BuildingPerformanceInput) -> Vec<PerformanceIssue> {
    let Some(ActiveCoolingEvidence {
        capacity:
            crate::tojuli::CoolingCapacityEvidence::AnnexAa {
                calculation,
                zone_calculations,
                ..
            },
        ..
    }) = &input.active_cooling
    else {
        return Vec::new();
    };
    let cooled = actively_cooled_zone_ids(input);
    let calculations = calculation
        .iter()
        .map(|aa| (aa, "activeCooling.capacity.calculation".to_string()))
        .chain(zone_calculations.iter().enumerate().map(|(index, aa)| {
            (
                aa,
                format!("activeCooling.capacity.zoneCalculations[{index}]"),
            )
        }));
    let mut issues = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (aa, path) in calculations {
        match aa.zone_id.as_deref() {
            None if cooled.len() > 1 => {
                issues.push(issue("annex_aa_zone_id_required", format!("{path}.zoneId")))
            }
            None => {}
            Some(zone) if !cooled.contains(&zone) => {
                issues.push(issue("annex_aa_zone_unknown", format!("{path}.zoneId")))
            }
            // The first calculation of a zone counts; a second one is a duplicate.
            Some(zone) if !seen.insert(zone) => {
                issues.push(issue("annex_aa_zone_duplicate", format!("{path}.zoneId")))
            }
            Some(_) => {}
        }
    }
    issues
}

fn active_cooling_matches(
    system: crate::tojuli::ActiveCoolingSystem,
    cooling: &CoolingSystem,
) -> bool {
    use crate::tojuli::ActiveCoolingSystem as A;
    cooling.generators.iter().any(|generator| {
        let kind = &generator.generator;
        match system {
            A::CompressionTable10_29 | A::HeatPumpWithCoolingEmitter => matches!(
                kind,
                CoolingGeneratorKind::Compression { .. }
                    | CoolingGeneratorKind::RoomAirConditioner { .. }
                    | CoolingGeneratorKind::UnknownCollective
                    | CoolingGeneratorKind::GasEngineCompression { .. }
            ),
            A::AbsorptionTable10_30 => matches!(
                kind,
                CoolingGeneratorKind::GasAbsorption { .. }
                    | CoolingGeneratorKind::AbsorptionExternalHeat { .. }
                    | CoolingGeneratorKind::AbsorptionChp { .. }
            ),
            A::FreeCoolingTable10_34 => matches!(
                kind,
                CoolingGeneratorKind::FreeCooling { source, .. }
                    if *source != FreeCoolingSource::DewPointCooling
            ),
            A::DewPointCoolingHumidifiedExhaust => matches!(
                kind,
                CoolingGeneratorKind::FreeCooling {
                    source: FreeCoolingSource::DewPointCooling,
                    ..
                }
            ),
            A::ExternalColdWithCoolingEmitter => {
                matches!(kind, CoolingGeneratorKind::ExternalCold)
            }
            A::SplitUnitsInEveryHabitableRoom => {
                matches!(kind, CoolingGeneratorKind::RoomAirConditioner { .. })
            }
            A::OtherUtility => true,
        }
    })
}

/// Chapter 13 context: scope, `A_g;tot` and the area-weighted heating setpoint.
/// Maatwerkadvies: actual annual net hot-water need `Q_W;nd`, kWh.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HotWaterNeedFit {
    pub annual_need_kwh: f64,
    pub source_reference: String,
}

/// Rescales a chapter 13 result to a fitted annual net need. The
/// need-dependent terms (net need, recovered heat, emission input and
/// delivery-set conversion) scale with `Q_W;nd`; circulation and storage
/// losses stay; generator output, carrier input, auxiliary and ambient
/// energy follow the generator output (linearised maatwerkadvies route,
/// not chapter 13 itself).
pub fn fit_hot_water_need(result: &mut HotWaterAssessment, annual_need_kwh: f64) {
    let base: f64 = result.months.iter().map(|month| month.net_need_kwh).sum();
    if base <= 0.0 || !annual_need_kwh.is_finite() || annual_need_kwh < 0.0 {
        return;
    }
    let factor = annual_need_kwh / base;
    let mut ratios = Vec::with_capacity(result.months.len());
    for month in result.months.iter_mut() {
        let emission = month.emission_input_kwh * (factor - 1.0);
        let conversion = month.conversion_loss_kwh * (factor - 1.0);
        let distribution = if month.distribution_efficiency > 0.0 {
            emission / month.distribution_efficiency
        } else {
            emission
        };
        let old_output = month.generator_output_kwh;
        let new_output = (old_output + distribution + conversion).max(0.0);
        let ratio = if old_output > 0.0 {
            new_output / old_output
        } else {
            factor
        };
        month.net_need_kwh *= factor;
        month.recovered_kwh *= factor;
        month.emission_input_kwh *= factor;
        month.conversion_loss_kwh *= factor;
        month.generator_output_kwh = new_output;
        month.carrier_input_kwh *= ratio;
        month.auxiliary_electricity_kwh *= ratio;
        month.ambient_heat_kwh *= ratio;
        // 13.3: the carriers booked per generator follow the output.
        month.electricity_kwh *= ratio;
        month.natural_gas_kwh *= ratio;
        month.oil_kwh *= ratio;
        month.district_heat_kwh *= ratio;
        ratios.push(ratio);
    }
    for generator in result.generators.iter_mut() {
        for (value, ratio) in generator.monthly_output_kwh.iter_mut().zip(&ratios) {
            *value *= ratio;
        }
    }
    result.annual_net_need_kwh = annual_need_kwh;
    result.annual_generator_output_kwh = result
        .months
        .iter()
        .map(|month| month.generator_output_kwh)
        .sum();
}

/// True when a zone carries a maatwerkadvies usage fit (ISSO 82.2/75.2).
/// Annex Z (p. 1133): the policy factors (table 14.1 burning hours among
/// them) are fixed for the label; any actual-use fit gives no label.
pub fn usage_fit_applied(input: &BuildingPerformanceInput) -> bool {
    input.hot_water_need_fit.is_some()
        || input
            .zone_inputs()
            .into_iter()
            .any(|zone| zone.usage_fit.is_some())
        || input
            .lighting
            .iter()
            .any(|zone| zone.burning_hours_factor.is_some())
}

/// The hot-water systems of the building with their input path.
/// Annex V regeneration of the space-heating heat pump, if any.
fn heating_regeneration(
    input: &BuildingPerformanceInput,
) -> Option<&crate::annex_v::RegenerationInput> {
    match &input.space_heating.generator {
        Generator::HeatPumpForfait(generator) => generator.regeneration.as_ref(),
        Generator::HeatPumpAnnexQ(generator) => generator.regeneration.as_ref(),
        _ => None,
    }
}

fn same_source_heat_pump(system: &HotWaterSystem) -> bool {
    matches!(
        system.generator,
        crate::domestic_hot_water::HotWaterGenerator::HeatPump {
            same_ground_source: true,
            ..
        }
    )
}

/// Annex V (V.1, p. 1115): Σ Q_W;dis;nren and η_W;gen (c_source = 1) of the
/// hot-water heat pumps on the regenerated ground source, for the V.1
/// denominator of the space-heating chain.
fn regeneration_hot_water(
    input: &BuildingPerformanceInput,
    context: HotWaterContext,
) -> Option<crate::space_heating_chain::RegenerationHotWater> {
    heating_regeneration(input)?;
    let fractions = hot_water_need_fractions(input).ok()?;
    let mut delivered = 0.0;
    let mut energy = 0.0;
    for ((system, _), fraction) in hot_water_system_list(input).into_iter().zip(fractions) {
        if !same_source_heat_pump(system) {
            continue;
        }
        let mut probe = system.clone();
        if let crate::domestic_hot_water::HotWaterGenerator::HeatPump {
            source_correction, ..
        } = &mut probe.generator
        {
            *source_correction = Some(1.0);
        }
        let mut context = context;
        context.need_fraction = fraction;
        let result = crate::domestic_hot_water::assess_hot_water(&probe, context).ok()?;
        for month in &result.months {
            delivered += month.generator_output_kwh;
            if month.generation_efficiency > 0.0 {
                energy += month.generator_output_kwh / month.generation_efficiency;
            }
        }
    }
    (delivered > 0.0 && energy > 0.0).then_some(crate::space_heating_chain::RegenerationHotWater {
        annual_kwh: delivered,
        generation_efficiency: delivered / energy,
    })
}

/// Table V.1 c_source of the regenerated ground source for the hot-water
/// heat pumps on it: annex Q reports R; the forfait route is evaluated as the
/// chain does (table COP with c_source = 1, V.1).
fn regeneration_source_correction(
    input: &BuildingPerformanceInput,
    chain_input: &SpaceHeatingChainInput,
    heating: &SpaceHeatingChainAssessment,
) -> Option<f64> {
    let regeneration = heating_regeneration(input)?;
    if let Some(output) = &heating.annex_q {
        return output
            .regeneration_degree
            .map(crate::annex_v::regeneration_correction);
    }
    let Generator::HeatPumpForfait(generator) = &input.space_heating.generator else {
        return None;
    };
    let mut probe = generator.forfait.clone();
    probe.source_correction_factor = Some(1.0);
    probe.source_correction_reference = Some("annex V".into());
    let cop = crate::forfait_heat_pump_draft::assess_forfait_heat_pump_draft(&probe).table_cop?;
    let heating_kwh: f64 = heating
        .monthly
        .iter()
        .map(|row| row.generator_output_kwh)
        .sum();
    let cooling: f64 = std::iter::once(&heating.demand)
        .chain(&heating.additional_zone_demands)
        .map(|zone| zone.annual_cooling_need_kwh.unwrap_or(0.0))
        .sum();
    let hot_water = chain_input.regeneration_hot_water;
    Some(
        crate::annex_v::calculate_regeneration(
            regeneration,
            crate::annex_v::RegenerationContext {
                heating_kwh,
                heating_efficiency: cop,
                hot_water_kwh: hot_water.map_or(0.0, |item| item.annual_kwh),
                hot_water_efficiency: hot_water.map_or(0.0, |item| item.generation_efficiency),
                annual_cooling_need_kwh: cooling,
                electricity_efficiency: 1.0 / 1.45,
            },
        )
        .correction,
    )
}

/// The hot-water input coupled to the other chains: the annex V c_source on
/// heat pumps on the regenerated ground source (table V.1), and W.3
/// Q_C;HP;si;mi from the cooling chain (10.6/10.9) on boosters without a
/// declared extraction, split equally (W.3 note 3). `None` when nothing
/// changes.
fn coupled_hot_water_input(
    input: &BuildingPerformanceInput,
    source_correction: Option<f64>,
    cooling: Option<&CoolingAssessment>,
) -> Option<BuildingPerformanceInput> {
    use crate::domestic_hot_water::HotWaterGenerator;
    let extraction: Option<Vec<f64>> = cooling
        .map(|assessment| {
            assessment
                .months
                .iter()
                .map(|month| month.booster_extraction_kwh)
                .collect::<Vec<f64>>()
        })
        .filter(|months| months.len() == 12 && months.iter().any(|value| *value > 0.0));
    let systems = || {
        input
            .hot_water
            .iter()
            .chain(input.additional_hot_water_systems.iter())
    };
    let boosters = systems()
        .filter(|system| {
            matches!(&system.generator, HotWaterGenerator::BoosterHeatPump(pump)
                if pump.cooling_extraction_kwh.is_none())
        })
        .count();
    let needs_source = source_correction.is_some()
        && systems().any(|system| {
            matches!(
                system.generator,
                HotWaterGenerator::HeatPump {
                    same_ground_source: true,
                    source_correction: None,
                    ..
                }
            )
        });
    if !needs_source && (extraction.is_none() || boosters == 0) {
        return None;
    }
    let patch = |system: &mut HotWaterSystem| match &mut system.generator {
        HotWaterGenerator::HeatPump {
            same_ground_source: true,
            source_correction: correction @ None,
            ..
        } => *correction = source_correction,
        HotWaterGenerator::BoosterHeatPump(pump) if pump.cooling_extraction_kwh.is_none() => {
            if let Some(months) = &extraction {
                pump.cooling_extraction_kwh = Some(
                    months
                        .iter()
                        .map(|value| value / boosters.max(1) as f64)
                        .collect(),
                );
            }
        }
        _ => {}
    };
    let mut coupled = input.clone();
    if let Some(system) = coupled.hot_water.as_mut() {
        patch(system);
    }
    for system in coupled.additional_hot_water_systems.iter_mut() {
        patch(system);
    }
    Some(coupled)
}

fn hot_water_system_list(input: &BuildingPerformanceInput) -> Vec<(&HotWaterSystem, String)> {
    input
        .hot_water
        .iter()
        .map(|system| (system, "hotWater".to_string()))
        .chain(
            input
                .additional_hot_water_systems
                .iter()
                .enumerate()
                .map(|(index, system)| (system, format!("additionalHotWaterSystems[{index}]"))),
        )
        .collect()
}

/// §13.2.4 `F_W;si` per system: 13.19a for dwellings, `None` (the system's
/// own need areas, 13.20) for utility buildings. `Err` when a dwelling with
/// several systems lacks the connected taps.
fn hot_water_need_fractions(input: &BuildingPerformanceInput) -> Result<Vec<Option<f64>>, ()> {
    let systems = hot_water_system_list(input);
    if systems.len() <= 1 || !matches!(input.calculation_scope, CalculationScope::Residential) {
        return Ok(vec![None; systems.len()]);
    }
    let taps: Vec<_> = systems
        .iter()
        .map(|(system, _)| system.connected_taps)
        .collect();
    crate::domestic_hot_water::residential_need_fractions(&taps)
        .map(|fractions| fractions.into_iter().map(Some).collect())
        .ok_or(())
}

/// All hot-water systems of the building, each with its share of the need,
/// summed for the energy performance; `Ok(None)` without hot water.
pub(crate) fn assess_hot_water_systems(
    input: &BuildingPerformanceInput,
    context: HotWaterContext,
    extras: &crate::domestic_hot_water::HotWaterExtras,
) -> Result<Option<HotWaterAssessment>, crate::domestic_hot_water::HotWaterIssue> {
    let systems = hot_water_system_list(input);
    let fractions =
        hot_water_need_fractions(input).map_err(|_| crate::domestic_hot_water::HotWaterIssue {
            code: "hot_water_connected_taps_required",
            path: "additionalHotWaterSystems".into(),
        })?;
    let mut results = Vec::with_capacity(systems.len());
    for ((system, path), fraction) in systems.into_iter().zip(fractions) {
        let mut context = context;
        context.need_fraction = fraction;
        let result = crate::domestic_hot_water::assess_hot_water_with(system, context, extras)
            .map_err(|mut error| {
                if path != "hotWater" {
                    error.path = error.path.replacen("hotWater", &path, 1);
                }
                error
            })?;
        results.push(result);
    }
    Ok(crate::domestic_hot_water::merge_hot_water(results))
}

/// Annual net hot-water need of all systems (13.15/13.19 with §13.2.4).
pub fn hot_water_annual_need_kwh(input: &BuildingPerformanceInput) -> Option<f64> {
    assess_hot_water_systems(
        input,
        hot_water_context(input),
        &crate::domestic_hot_water::HotWaterExtras::default(),
    )
    .ok()
    .flatten()
    .map(|result| result.annual_net_need_kwh)
}

fn hot_water_context(input: &BuildingPerformanceInput) -> HotWaterContext {
    let zones = input.zone_inputs().into_iter();
    let (weighted, standard, area) =
        zones.fold((0.0, 0.0, 0.0), |(weighted, standard, area), zone| {
            (
                weighted + zone.setpoints.heating_c * zone.usable_floor_area_m2,
                standard + zone.usage_function.heating_setpoint_c() * zone.usable_floor_area_m2,
                area + zone.usable_floor_area_m2,
            )
        });
    HotWaterContext {
        residential: matches!(input.calculation_scope, CalculationScope::Residential),
        usable_floor_area_m2: input.total_usable_floor_area_m2,
        heated_ambient_c: if area > 0.0 { weighted / area } else { 20.0 },
        space_heating: None,
        // 13.69a/13.137a: table 7.13.
        standard_setpoint_c: (area > 0.0).then(|| standard / area),
        levelled_setpoint_c: None,
        need_fraction: None,
    }
}

/// 13.7.2.2.3 inputs of solar combi systems from a chain run without solar
/// gains: `Q_H;nod;out + Q_H;nod;ls`, `f_gebouw;si;H` and the design
/// temperatures of table 9.14 (class of the distribution system, else of a
/// product boiler, else 90/70 as in §9.4).
fn solar_space_heating(
    input: &BuildingPerformanceInput,
    heating: &SpaceHeatingChainAssessment,
) -> Option<SolarSpaceHeating> {
    if heating.monthly.len() != 12 {
        return None;
    }
    let chain = &input.space_heating;
    let zone_area: f64 = std::iter::once(&chain.demand)
        .chain(chain.additional_zones.iter().map(|zone| &zone.demand))
        .map(|demand| demand.usable_floor_area_m2)
        .sum();
    let building_fraction = chain
        .collective_connection
        .as_ref()
        .filter(|connection| connection.connected_usable_area_m2 > 0.0)
        .map_or(1.0, |connection| {
            (zone_area / connection.connected_usable_area_m2).min(1.0)
        });
    let class = chain
        .distribution_system
        .as_ref()
        .and_then(|system| system.design_temperature_class)
        .or(match &chain.generator {
            crate::space_heating_chain::Generator::ProductBoiler(generator) => {
                generator.design_temperature_class
            }
            _ => None,
        })
        .unwrap_or(crate::heating_distribution::DesignTemperatureClass::C90);
    let (supply, spread) = class.design();
    Some(SolarSpaceHeating {
        node_kwh: std::array::from_fn(|index| {
            let row = &heating.monthly[index];
            row.generator_output_kwh + row.solar_gain_kwh
        }),
        building_fraction,
        design_supply_c: supply,
        design_return_c: supply - spread,
    })
}

/// Chapter 10: one system for every zone, or several systems each for its
/// own zones (§10.2), combined into the building total.
fn cooling_assessment(
    input: &BuildingPerformanceInput,
    heating: &SpaceHeatingChainAssessment,
) -> Option<CoolingAssessment> {
    if !input.has_cooling() {
        return None;
    }
    let areas = input
        .zone_inputs()
        .into_iter()
        .map(|zone| zone.usable_floor_area_m2);
    let zones: Vec<CoolingZoneNeed> = std::iter::once(&heating.demand)
        .chain(&heating.additional_zone_demands)
        .zip(areas)
        .map(|(demand, area)| CoolingZoneNeed {
            usable_floor_area_m2: area,
            need_kwh: std::array::from_fn(|index| demand.monthly[index].cooling.need_kwh),
            ahu_load_kwh: std::array::from_fn(|index| {
                demand
                    .ventilation
                    .as_ref()
                    .and_then(|result| result.months.get(index))
                    .map_or(0.0, |month| month.ahu_cooling_kwh)
            }),
            // 10.19/10.20: without recoverable losses, with the supply-air
            // term of chapter 11.
            limit_need_kwh: Some(std::array::from_fn(|index| {
                let extra = demand
                    .ventilation
                    .as_ref()
                    .and_then(|result| result.months.get(index))
                    .map_or(0.0, |month| month.cooling_limit_air_kwh);
                crate::monthly_demand::cooling_need_with_extra_transfer(
                    &demand.monthly[index].cooling,
                    extra,
                )
            })),
        })
        .collect();
    // 10.84: Σ(Q_H;gen;out − E_H;gen;in) per heating system, only of heat
    // pumps with the ground storage (WKO) as source.
    let extraction: [f64; 12] = std::array::from_fn(|index| {
        heating
            .heat_pump_systems
            .iter()
            .filter(|system| system.ground_storage_source)
            .map(|system| {
                let out = system
                    .heat_pump_output_kwh
                    .get(index)
                    .copied()
                    .unwrap_or(0.0);
                let input = system
                    .generator_electricity_kwh
                    .get(index)
                    .copied()
                    .unwrap_or(0.0);
                (out - input).max(0.0)
            })
            .sum()
    });
    let residential = matches!(input.calculation_scope, CalculationScope::Residential);
    if let Some(system) = &input.cooling {
        return Some(assess_cooling(
            system,
            CoolingContext {
                zones: &zones,
                residential,
                heat_pump_source_extraction_kwh: extraction,
            },
        ));
    }
    // §10.2: each system for its own zones. The 10.84 test is evaluated
    // once over the cold all ground-storage free-cooling generators with
    // `heatPumpSource` return; the surcharge is split over those systems
    // by their returned cold (equally when none returns any).
    let ids = input.zone_ids();
    let parts: Vec<crate::space_cooling::ServedCoolingResult> = input
        .cooling_systems
        .iter()
        .map(|served| {
            let zone_indexes: Vec<usize> = ids
                .iter()
                .enumerate()
                .filter(|(_, id)| served.zone_ids.iter().any(|zone| zone == *id))
                .map(|(index, _)| index)
                .collect();
            let own: Vec<CoolingZoneNeed> =
                zone_indexes.iter().map(|index| zones[*index]).collect();
            let assessment = assess_cooling(
                &served.system,
                CoolingContext {
                    zones: &own,
                    residential,
                    heat_pump_source_extraction_kwh: [0.0; 12],
                },
            );
            crate::space_cooling::ServedCoolingResult {
                zone_indexes,
                assessment,
            }
        })
        .collect();
    let mut parts = parts;
    let extracted: f64 = extraction.iter().sum();
    let returns: Vec<(usize, f64)> = parts
        .iter()
        .enumerate()
        .filter_map(|(index, part)| part.assessment.regeneration_return_kwh.map(|r| (index, r)))
        .collect();
    let returned: f64 = returns.iter().map(|(_, value)| value).sum();
    let surcharge = crate::space_cooling::regeneration_surcharge_kwh(extracted, returned);
    if surcharge > 0.0 {
        for (index, value) in &returns {
            let share = if returned > 0.0 {
                value / returned
            } else {
                1.0 / returns.len() as f64
            };
            for row in parts[*index].assessment.months.iter_mut().skip(3).take(6) {
                row.electricity_kwh += surcharge * share;
            }
        }
    }
    Some(crate::space_cooling::combine_cooling(parts, zones.len()))
}

/// The generator the `heatPumpRenewable` evidence belongs to: the first
/// heating system (main first, §9.2) with an electric, annex Q or gas heat
/// pump; the main generator otherwise.
fn heat_pump_generator(input: &BuildingPerformanceInput) -> &Generator {
    input
        .heating_systems()
        .into_iter()
        .map(|system| &system.generator)
        .find(|generator| {
            generator.heat_pump().is_some()
                || generator.annex_q().is_some()
                || generator.has_gas_heat_pump()
        })
        .unwrap_or(&input.space_heating.generator)
}

/// §9.2: a zone belongs to exactly one heating system.
/// Inputs the active edition has no route for give `route_not_in_edition`;
/// an edition without a profile gives `edition_not_implemented`.
fn validate_edition(input: &BuildingPerformanceInput, issues: &mut Vec<PerformanceIssue>) {
    let version = norm_versions::current();
    if !version.implemented() {
        issues.push(issue("edition_not_implemented", "normVersion"));
        return;
    }
    let profile = norm_versions::profile();
    // 5.5.8: f_BACS 1,05 exists from 2025+C1 only.
    if !profile.bacs_factor_route && (input.bacs_factor - 1.0).abs() > 1e-9 {
        issues.push(issue("route_not_in_edition", "bacsFactor"));
    }
    // EER_bron of 9.6.8.1.1.2.3 exists in NTA 8800:2024 only (p. 346).
    // Also in NTA 8800:2023 (p. 349).
    if !profile.heat_pump_source_route.books_table_sources()
        && input
            .external_supply
            .collective_heat_pump_source
            .as_ref()
            .is_some_and(|source| source.realised_from_2013.is_some())
    {
        issues.push(issue(
            "route_not_in_edition",
            "externalSupply.collectiveHeatPumpSource.realisedFrom2013",
        ));
    }
    if !profile.roof_edge_obstruction {
        for (index, system) in input.pv_systems.iter().enumerate() {
            if matches!(
                system.obstruction,
                Some(crate::solar_shading::CollectorObstruction::RoofEdge { .. })
            ) {
                issues.push(issue(
                    "route_not_in_edition",
                    format!("pvSystems[{index}].obstruction"),
                ));
            }
        }
    }
    if !profile.permanent_shading_routes {
        let chains = std::iter::once((&input.space_heating, "spaceHeating".to_string())).chain(
            input
                .additional_heating_systems
                .iter()
                .enumerate()
                .map(|(index, system)| (system, format!("additionalHeatingSystems[{index}]"))),
        );
        for (chain, chain_path) in chains {
            let demands = std::iter::once((&chain.demand, format!("{chain_path}.demand"))).chain(
                chain
                    .additional_zones
                    .iter()
                    .enumerate()
                    .map(|(index, zone)| {
                        (
                            &zone.demand,
                            format!("{chain_path}.additionalZones[{index}].demand"),
                        )
                    }),
            );
            for (demand, demand_path) in demands {
                for (index, window) in demand.windows.iter().enumerate() {
                    let Some(glazing) = window.glazing.as_ref() else {
                        continue;
                    };
                    let path = format!("{demand_path}.windows[{index}].glazing");
                    // 7.6.6.1.2 table 7.4 (2025 p. 190): solar-control glass
                    // g 0,40 is new in 2025+C1.
                    if glazing.glazing_type == Some(crate::solar_shading::GlazingType::SolarControl)
                    {
                        issues.push(issue("route_not_in_edition", format!("{path}.glazingType")));
                    }
                    // 7.6.6.1.3.2/7.6.6.1.3.3 (2025 p. 192–195): fixed and
                    // rotatable louvres without ISO 15099 data are new.
                    if glazing.fixed_louvres.is_some() {
                        issues.push(issue(
                            "route_not_in_edition",
                            format!("{path}.fixedLouvres"),
                        ));
                    }
                }
            }
        }
    }
}

fn validate_heating_systems(input: &BuildingPerformanceInput, issues: &mut Vec<PerformanceIssue>) {
    let mut seen = std::collections::HashSet::new();
    for id in input.zone_ids() {
        if !seen.insert(id) {
            issues.push(issue(
                "heating_system_zone_twice",
                "additionalHeatingSystems",
            ));
        }
    }
}

/// Bbl rows 1a–1e (woonfuncties).
fn residential_bbl_function(function: BblFunction) -> bool {
    matches!(
        function,
        BblFunction::ResidentialBuilding
            | BblFunction::OtherResidential
            // p. 136: 'andere logiesfunctie' (vakantiewoning) is woningbouw.
            | BblFunction::OtherLodging
            | BblFunction::Caravan
            | BblFunction::FloatingBuildingAfter2018Berth
            | BblFunction::FloatingBuildingOtherBerth
    )
}

/// Tolerance on Σ function areas against A_g;tot: 0,5 % or 0,5 m².
fn function_area_sum_matches(sum: f64, total: f64) -> bool {
    (sum - total).abs() <= (0.005 * total.abs()).max(0.5)
}

/// §5.3.1 (p. 70): residential and utility functions are determined
/// separately and never area-weighted together; the function lists
/// describe the whole A_g;tot of the calculation.
fn validate_function_lists(input: &BuildingPerformanceInput, issues: &mut Vec<PerformanceIssue>) {
    let residential_scope = matches!(input.calculation_scope, CalculationScope::Residential);
    if !input.bbl_functions.is_empty() {
        let area_sum: f64 = input.bbl_functions.iter().map(|part| part.area_m2).sum();
        if !area_sum.is_finite()
            || input
                .bbl_functions
                .iter()
                .any(|part| !part.area_m2.is_finite() || part.area_m2 <= 0.0)
        {
            issues.push(issue("bbl_function_areas_invalid", "bblFunctions"));
        }
        let dwelling = input
            .bbl_functions
            .iter()
            .filter(|part| residential_bbl_function(part.function))
            .count();
        if dwelling > 0 && dwelling < input.bbl_functions.len() {
            issues.push(issue(
                "bbl_functions_residential_utility_mixed",
                "bblFunctions",
            ));
        } else if (dwelling > 0) != residential_scope {
            issues.push(issue("bbl_functions_scope_mismatch", "bblFunctions"));
        }
    } else if let Some(function) = input.bbl_function {
        if residential_bbl_function(function) != residential_scope {
            issues.push(issue("bbl_functions_scope_mismatch", "bblFunction"));
        }
    }
    if residential_scope {
        if input
            .label_functions
            .iter()
            .any(|part| part.function != LabelFunction::Residential)
        {
            issues.push(issue("label_function_scope_mismatch", "labelFunctions"));
        }
    } else {
        if input
            .label_functions
            .iter()
            .map(|part| part.function)
            .any(|function| function == LabelFunction::Residential)
        {
            // Omgevingsregeling bijlage X has no woonfunctie column.
            issues.push(issue(
                "label_functions_residential_in_utility",
                "labelFunctions",
            ));
        }
    }
    if !input.label_functions.is_empty() {
        let area_sum: f64 = input.label_functions.iter().map(|part| part.area_m2).sum();
        if !area_sum.is_finite()
            || input
                .label_functions
                .iter()
                .any(|part| !part.area_m2.is_finite() || part.area_m2 <= 0.0)
        {
            issues.push(issue("label_function_areas_invalid", "labelFunctions"));
        }
    }
}

/// Function areas are typed in, often from permit or BAG data (NEN 2580),
/// while A_g;tot follows §6.6.2–6.6.4 (p. 158): a sum that differs from
/// A_g;tot is reported but does not stop the calculation.
fn function_area_warnings(input: &BuildingPerformanceInput) -> Vec<PerformanceIssue> {
    let total = input.total_usable_floor_area_m2;
    let mut warnings = Vec::new();
    if !total.is_finite() || total <= 0.0 {
        return warnings;
    }
    if !input.bbl_functions.is_empty() {
        let sum: f64 = input.bbl_functions.iter().map(|part| part.area_m2).sum();
        if sum.is_finite()
            && input
                .bbl_functions
                .iter()
                .all(|part| part.area_m2.is_finite() && part.area_m2 > 0.0)
            && !function_area_sum_matches(sum, total)
        {
            warnings.push(issue("bbl_function_areas_sum_mismatch", "bblFunctions"));
        }
    }
    if !input.label_functions.is_empty() {
        let sum: f64 = input.label_functions.iter().map(|part| part.area_m2).sum();
        if sum.is_finite()
            && input
                .label_functions
                .iter()
                .all(|part| part.area_m2.is_finite() && part.area_m2 > 0.0)
            && !function_area_sum_matches(sum, total)
        {
            warnings.push(issue("label_function_areas_sum_mismatch", "labelFunctions"));
        }
    }
    warnings
}

fn aggregate_declared_energy_overflows<'a>(profiles: impl Iterator<Item = &'a Vec<f64>>) -> bool {
    let mut total = 0.0;
    for monthly in profiles {
        if !twelve_nonnegative(monthly) {
            return false;
        }
        let annual: f64 = monthly.iter().sum();
        if !annual.is_finite() {
            return false; // The individual stream already has its own audit issue.
        }
        total += annual;
    }
    !total.is_finite()
}

fn validate(input: &BuildingPerformanceInput, issues: &mut Vec<PerformanceIssue>) {
    // 13.156a: E_W;gen;in;PFHRD needs the heating gas of the same combi.
    for (system, path) in hot_water_system_list(input) {
        let pfhrd = std::iter::once(&system.generator)
            .chain(system.additional_generators.iter().map(|unit| &unit.generator))
            .any(|generator| {
                matches!(generator, crate::domestic_hot_water::HotWaterGenerator::MeasuredTwoProfiles(test)
                    if test.pfhrd.is_some())
            });
        if pfhrd && !heating_by_gas_boiler(&input.space_heating.generator) {
            issues.push(issue(
                "pfhrd_requires_gas_boiler_heating",
                format!("{path}.generator.pfhrd"),
            ));
        }
    }
    let collective_source = input.heating_systems().into_iter().any(|system| {
        system
            .generator
            .heat_pump()
            .is_some_and(|(_, source)| source != SourceSystem::Individual)
    });
    // NTA 8800:2024 (p. 323): any table source of at least 15 °C books its
    // heat; NTA 8800:2023 books it from 20 °C (p. 326) and keeps EER_bron
    // of the declared 15–20 °C source (p. 349).
    let warm_source_2024 = norm_versions::profile()
        .heat_pump_source_route
        .books_table_sources()
        && input.heating_systems().into_iter().any(|system| {
            system.generator.heat_pump().is_some_and(|(forfait, _)| {
                matches!(
                    forfait.source,
                    crate::forfait_heat_pump_draft::TableSource::Collective15To20C
                        | crate::forfait_heat_pump_draft::TableSource::Collective20To40C
                        | crate::forfait_heat_pump_draft::TableSource::CollectiveAtLeast40C
                )
            })
        });
    if input.external_supply.collective_heat_pump_source.is_some()
        && !collective_source
        && !warm_source_2024
    {
        issues.push(issue(
            "collective_heat_pump_source_unused",
            "externalSupply.collectiveHeatPumpSource",
        ));
    }
    if let Generator::ExternalHeat(generator) = &input.space_heating.generator {
        if generator.quality_declaration_present != input.external_supply.heating.is_some() {
            // §5.8: a declared supply needs its annex P values, and back.
            issues.push(issue(
                "external_heat_declaration_mismatch",
                "externalSupply.heating",
            ));
        }
    }
    if !input.total_usable_floor_area_m2.is_finite() || input.total_usable_floor_area_m2 <= 0.0 {
        issues.push(issue("usable_floor_area_invalid", "totalUsableFloorAreaM2"));
    }
    if input.area_source_reference.trim().is_empty() {
        issues.push(issue("source_reference_required", "areaSourceReference"));
    }
    if input.bacs_factor != 1.0 && input.bacs_factor != 1.05 {
        issues.push(issue("bacs_factor_invalid", "bacsFactor"));
    } else if input.bacs_factor == 1.05
        && matches!(input.calculation_scope, CalculationScope::Residential)
    {
        // §5.5.8: the 1,05 correction applies to utility buildings only.
        issues.push(issue("bacs_factor_residential_invalid", "bacsFactor"));
    }
    let zone_area: f64 = input
        .zone_inputs()
        .into_iter()
        .map(|zone| zone.usable_floor_area_m2)
        .sum();
    if (zone_area - input.total_usable_floor_area_m2).abs()
        > 1e-6 * input.total_usable_floor_area_m2.abs().max(1.0)
    {
        issues.push(issue("zone_area_sum_mismatch", "totalUsableFloorAreaM2"));
    }
    validate_function_lists(input, issues);
    let residential = matches!(input.calculation_scope, CalculationScope::Residential);
    if let Some(area) = input.loss_area_m2 {
        if !area.is_finite() || area <= 0.0 {
            issues.push(issue("loss_area_invalid", "lossAreaM2"));
        }
        if input
            .loss_area_source_reference
            .as_deref()
            .map_or(true, |value| value.trim().is_empty())
        {
            issues.push(issue(
                "source_reference_required",
                "lossAreaSourceReference",
            ));
        }
    }
    match input.label_function {
        Some(LabelFunction::Residential) if !residential => {
            issues.push(issue("label_function_scope_mismatch", "labelFunction"));
        }
        Some(function) if residential && function != LabelFunction::Residential => {
            issues.push(issue("label_function_scope_mismatch", "labelFunction"));
        }
        _ => {}
    }
    if input.bacs_source_reference.trim().is_empty() {
        issues.push(issue("source_reference_required", "bacsSourceReference"));
    }
    if !input.use_inventory_complete {
        issues.push(issue("use_inventory_incomplete", "useInventoryComplete"));
    }
    if !input.production_inventory_complete {
        issues.push(issue(
            "production_inventory_incomplete",
            "productionInventoryComplete",
        ));
    }
    match (&input.storage, input.battery_storage_present) {
        (None, true) => issues.push(issue("storage_capacity_required", "storage")),
        (Some(_), false) => issues.push(issue(
            "storage_without_storage_present",
            "batteryStoragePresent",
        )),
        (Some(storage), true) => {
            for (value, field) in [
                (
                    storage.building_bound_electrical_kwh,
                    "storage.buildingBoundElectricalKwh",
                ),
                (
                    storage.building_bound_thermal_kwh,
                    "storage.buildingBoundThermalKwh",
                ),
            ] {
                if !value.is_finite() || value < 0.0 {
                    issues.push(issue("storage_capacity_invalid", field));
                }
            }
            if storage.building_bound_electrical_kwh.is_finite()
                && storage.building_bound_thermal_kwh.is_finite()
                && !(storage.building_bound_electrical_kwh + storage.building_bound_thermal_kwh)
                    .is_finite()
            {
                issues.push(issue("storage_capacity_invalid", "storage"));
            }
            if storage.source_reference.trim().is_empty() {
                issues.push(issue(
                    "source_reference_required",
                    "storage.sourceReference",
                ));
            }
        }
        (None, false) => {}
    }
    let mut ids = HashSet::new();
    for (index, item) in input.declared_uses.iter().enumerate() {
        let path = format!("declaredUses[{index}]");
        if item.id.trim().is_empty() || !ids.insert(item.id.as_str()) {
            issues.push(issue("id_invalid", format!("{path}.id")));
        }
        if !twelve_nonnegative(&item.monthly_kwh) {
            issues.push(issue(
                "monthly_values_invalid",
                format!("{path}.monthlyKwh"),
            ));
        } else if !item.monthly_kwh.iter().sum::<f64>().is_finite() {
            issues.push(issue(
                "annual_energy_overflow",
                format!("{path}.monthlyKwh"),
            ));
        }
        if item.service.electric_only() && item.carrier != Carrier::El {
            issues.push(issue(
                "service_carrier_must_be_electricity",
                format!("{path}.carrier"),
            ));
        }
        if item.service == Service::Lighting
            && matches!(input.calculation_scope, CalculationScope::Residential)
        {
            // Draft 5.20 note 3: lighting energy is 0 for residential buildings.
            issues.push(issue(
                "residential_lighting_must_be_omitted",
                format!("{path}.service"),
            ));
        }
        if item.source_reference.trim().is_empty() {
            issues.push(issue(
                "source_reference_required",
                format!("{path}.sourceReference"),
            ));
        }
    }
    for (index, item) in input.declared_renewable_heat.iter().enumerate() {
        let path = format!("declaredRenewableHeat[{index}]");
        if item.id.trim().is_empty() || !ids.insert(item.id.as_str()) {
            issues.push(issue("id_invalid", format!("{path}.id")));
        }
        if !twelve_nonnegative(&item.monthly_kwh) {
            issues.push(issue(
                "monthly_values_invalid",
                format!("{path}.monthlyKwh"),
            ));
        } else if !item.monthly_kwh.iter().sum::<f64>().is_finite() {
            issues.push(issue(
                "annual_energy_overflow",
                format!("{path}.monthlyKwh"),
            ));
        }
        if item.source_reference.trim().is_empty() {
            issues.push(issue(
                "source_reference_required",
                format!("{path}.sourceReference"),
            ));
        }
    }
    if aggregate_declared_energy_overflows(input.declared_uses.iter().map(|item| &item.monthly_kwh))
    {
        issues.push(issue("annual_energy_overflow", "declaredUses"));
    }
    if aggregate_declared_energy_overflows(
        input
            .declared_renewable_heat
            .iter()
            .map(|item| &item.monthly_kwh),
    ) {
        issues.push(issue("annual_energy_overflow", "declaredRenewableHeat"));
    }
    if input.cooling.is_some() && !input.cooling_systems.is_empty() {
        issues.push(issue(
            "cooling_and_cooling_systems_exclusive",
            "coolingSystems",
        ));
    }
    let zone_ids = input.zone_ids();
    let mut served_zones: Vec<&str> = Vec::new();
    for (index, served) in input.cooling_systems.iter().enumerate() {
        let path = format!("coolingSystems[{index}]");
        if served.zone_ids.is_empty() {
            issues.push(issue("cooling_zones_required", format!("{path}.zoneIds")));
        }
        for (zone_index, zone) in served.zone_ids.iter().enumerate() {
            let zone_path = format!("{path}.zoneIds[{zone_index}]");
            if !zone_ids.contains(&zone.as_str()) {
                issues.push(issue("cooling_zone_unknown", zone_path));
            } else if served_zones.contains(&zone.as_str()) {
                // §10.2: a zone belongs to one cooling system.
                issues.push(issue("cooling_zone_served_twice", zone_path));
            } else {
                served_zones.push(zone.as_str());
            }
        }
    }
    let systems = input.cooling_list();
    for (index, (system, served)) in systems.iter().enumerate() {
        let path = if served.is_some() {
            let offset = usize::from(input.cooling.is_some());
            format!("coolingSystems[{}].system", index - offset)
        } else {
            "cooling".to_string()
        };
        issues.extend(
            validate_cooling(system, &path)
                .into_iter()
                .map(|item| issue(item.code, item.path)),
        );
    }
    if !systems.is_empty() {
        if input.declared_uses.iter().any(|item| {
            matches!(
                item.service,
                Service::SpaceCooling | Service::SpaceCoolingAuxiliary
            )
        }) {
            issues.push(issue("cooling_double_count", "cooling"));
        }
        if let Some(evidence) = &input.active_cooling {
            if !systems
                .iter()
                .any(|(system, _)| active_cooling_matches(evidence.system, system))
            {
                issues.push(issue(
                    "active_cooling_system_inconsistent",
                    "activeCooling.system",
                ));
            }
        }
    }
    let chapter_11_zones = input
        .zone_inputs()
        .into_iter()
        .any(|demand| demand.ventilation.is_some());
    if chapter_11_zones
        && input
            .declared_uses
            .iter()
            .any(|item| item.service == Service::VentilationFans)
    {
        // Chapter 11 already yields the fan energy.
        issues.push(issue("ventilation_fans_double_count", "declaredUses"));
    }
    if !input.pv_systems.is_empty()
        && input
            .on_site_production
            .iter()
            .any(|item| matches!(item.kind, ProductionKind::Pv | ProductionKind::Pvt))
    {
        // One route for solar electricity, so the same array cannot count twice.
        issues.push(issue("pv_route_mixed", "onSiteProduction"));
    }
    if !hot_water_system_list(input).is_empty() && !input.declared_renewable_heat.is_empty() {
        // Ambient heat of a calculated hot-water heat pump is derived here.
        issues.push(issue(
            "hot_water_renewable_double_count",
            "declaredRenewableHeat",
        ));
    }
    if input.active_cooling.is_some()
        && !input.has_cooling()
        && !input
            .declared_uses
            .iter()
            .any(|item| item.service == Service::SpaceCooling)
    {
        // §5.7.1: TOjuli = 0 needs an active cooling system.
        issues.push(issue(
            "active_cooling_without_cooling_system",
            "activeCooling",
        ));
    }
    issues.extend(annex_aa_zone_issues(input));
    if !input.lighting.is_empty() {
        if residential {
            // 14.2.1: W_L;spec = 0 for the indicators of dwellings.
            issues.push(issue("residential_lighting_must_be_omitted", "lighting"));
        }
        if input
            .declared_uses
            .iter()
            .any(|item| item.service == Service::Lighting)
        {
            issues.push(issue("lighting_double_count", "lighting"));
        }
        let zones: Vec<(&str, f64)> = input
            .zone_inputs()
            .into_iter()
            .map(|zone| (zone.zone_id.as_str(), zone.usable_floor_area_m2))
            .collect();
        let mut seen = HashSet::new();
        for (index, item) in input.lighting.iter().enumerate() {
            let path = format!("lighting[{index}]");
            match zones.iter().find(|zone| zone.0 == item.zone_id) {
                Some((_, area)) if seen.insert(item.zone_id.as_str()) => issues.extend(
                    validate_lighting(item, *area, &path)
                        .into_iter()
                        .map(|found| issue(found.code, found.path)),
                ),
                _ => issues.push(issue("lighting_zone_unknown", format!("{path}.zoneId"))),
            }
        }
        if seen.len() != zones.len() {
            issues.push(issue("lighting_zone_missing", "lighting"));
        }
    }
    if !input.additional_hot_water_systems.is_empty() && input.hot_water.is_none() {
        // Further systems need the main `hotWater` system.
        issues.push(issue("hot_water_main_system_required", "hotWater"));
    }
    // 13.20: utility systems serve distinct areas; together at most A_g.
    let served: f64 = hot_water_system_list(input)
        .into_iter()
        .filter_map(|(system, _)| match &system.need {
            crate::domestic_hot_water::HotWaterNeed::Utility { areas, .. } => {
                Some(areas.iter().map(|item| item.area_m2).sum::<f64>())
            }
            _ => None,
        })
        .sum();
    if served > input.total_usable_floor_area_m2 * (1.0 + 1e-9) + 1e-6 {
        issues.push(issue(
            "hot_water_served_area_exceeds_building",
            "additionalHotWaterSystems",
        ));
    }
    if hot_water_need_fractions(input).is_err() {
        // 13.19a needs n_b;si and n_k;si of every system.
        issues.push(issue(
            "hot_water_connected_taps_required",
            "additionalHotWaterSystems",
        ));
    }
    // 11.23 has one return-air hot-water flow/time pair in the current
    // building coupling; merging separate systems keeps only the first.
    if hot_water_system_list(input)
        .into_iter()
        .filter(|(system, _)| crate::domestic_hot_water::exhaust_air_heat_pump_count(system) > 0)
        .count()
        > 1
    {
        issues.push(issue(
            "hot_water_multiple_exhaust_air_pumps_unsupported",
            "additionalHotWaterSystems",
        ));
    }
    // The merged assessment retains one heating-side CHP share; two linked
    // systems would silently discard the later one.
    if hot_water_system_list(input)
        .into_iter()
        .filter(|(system, _)| crate::domestic_hot_water::combi_chp_heating_link_count(system) > 0)
        .count()
        > 1
    {
        issues.push(issue(
            "hot_water_multiple_combi_chp_links_unsupported",
            "additionalHotWaterSystems",
        ));
    }
    // A multiple heating set accumulates method-1 CHP output and input from
    // every unit. The combi rebooking can replace only one unit's share.
    let linked_water_chp = hot_water_system_list(input)
        .into_iter()
        .any(|(system, _)| crate::domestic_hot_water::combi_chp_heating_link_count(system) > 0);
    if linked_water_chp {
        fn method1_chp_count(generator: &Generator) -> usize {
            match generator {
                Generator::Chp(chp) => usize::from(chp.method1.is_some()),
                Generator::Multiple(set) => set
                    .generators
                    .iter()
                    .map(|part| method1_chp_count(&part.generator))
                    .sum(),
                _ => 0,
            }
        }
        if method1_chp_count(&input.space_heating.generator) > 1 {
            issues.push(issue(
                "hot_water_combi_chp_multiple_heating_units_unsupported",
                "spaceHeating.generator",
            ));
        }
    }
    // A claimed combi appliance needs the heating-side method-1 result.
    // Otherwise chapter 13 silently falls back to a hot-water-only CHP.
    if input.space_heating.generator.micro_chp().is_none() {
        if let Some((_, path)) = hot_water_system_list(input)
            .into_iter()
            .find(|(system, _)| crate::domestic_hot_water::combi_chp_heating_link_count(system) > 0)
        {
            issues.push(issue("hot_water_combi_chp_heating_source_required", path));
        }
    }
    // The joint month is evaluated with the heating product. Different
    // calculation inputs on the linked water generator would be ignored;
    // evidence references and recorded hydraulics do not enter that month.
    if let Some(heating_product) = input.space_heating.generator.micro_chp() {
        let calculation_data = |product: &crate::micro_chp::MicroChp| {
            let mut effective = product.clone();
            effective
                .standby_loss_kw
                .get_or_insert(crate::micro_chp::DEFAULT_STANDBY_LOSS_KW);
            effective.pilot_kw.get_or_insert(0.0);
            effective.standby_electric_kw.get_or_insert(0.0);
            let mut value = serde_json::to_value(effective).expect("typed CHP serializes");
            let fields = value.as_object_mut().expect("CHP serializes as object");
            fields.remove("testReportReference");
            fields.remove("hydraulics");
            if let Some(storage) = fields
                .get_mut("storage")
                .and_then(serde_json::Value::as_object_mut)
            {
                storage.remove("sourceReference");
            }
            value
        };
        let heating_value = calculation_data(heating_product);
        for (system, path) in hot_water_system_list(input) {
            let generators = std::iter::once((&system.generator, format!("{path}.generator")))
                .chain(
                    system
                        .additional_generators
                        .iter()
                        .enumerate()
                        .map(|(index, unit)| {
                            (
                                &unit.generator,
                                format!("{path}.additionalGenerators[{index}].generator"),
                            )
                        }),
                );
            for (generator, generator_path) in generators {
                if let crate::domestic_hot_water::HotWaterGenerator::Chp(chp) = generator {
                    if chp.also_space_heating
                        && chp
                            .method1
                            .as_ref()
                            .is_some_and(|product| calculation_data(product) != heating_value)
                    {
                        issues.push(issue(
                            "hot_water_combi_chp_product_mismatch",
                            format!("{generator_path}.method1"),
                        ));
                    }
                }
            }
        }
    }
    for (system, path) in hot_water_system_list(input).into_iter().skip(1) {
        issues.extend(
            validate_hot_water(system, hot_water_context(input), &path)
                .into_iter()
                .map(|item| issue(item.code, item.path)),
        );
    }
    if let Some(system) = &input.hot_water {
        issues.extend(
            validate_hot_water(system, hot_water_context(input), "hotWater")
                .into_iter()
                .map(|item| issue(item.code, item.path)),
        );
        if input.declared_uses.iter().any(|item| {
            matches!(
                item.service,
                Service::DomesticHotWater | Service::DomesticHotWaterAuxiliary
            )
        }) {
            issues.push(issue("hot_water_double_count", "hotWater"));
        }
    }
    issues.extend(
        crate::domestic_hot_water::validate_standalone_solar(
            &input.space_heating_solar,
            "spaceHeatingSolar",
        )
        .into_iter()
        .map(|item| issue(item.code, item.path)),
    );
    for (index, system) in input.pv_systems.iter().enumerate() {
        let path = format!("pvSystems[{index}]");
        if !ids.insert(system.id.as_str()) {
            issues.push(issue("id_invalid", format!("{path}.id")));
        }
        issues.extend(
            validate_pv(system, &path)
                .into_iter()
                .map(|item| issue(item.code, item.path)),
        );
    }
    for (index, item) in input.on_site_production.iter().enumerate() {
        let path = format!("onSiteProduction[{index}]");
        // 16.5/16.17: wind energy cannot yet be determined, E_el;wind = 0.
        if item.kind == ProductionKind::Wind && item.monthly_kwh.iter().any(|value| *value > 0.0) {
            issues.push(issue(
                "wind_production_not_determinable",
                format!("{path}.monthlyKwh"),
            ));
        }
        if item.id.trim().is_empty() || !ids.insert(item.id.as_str()) {
            issues.push(issue("id_invalid", format!("{path}.id")));
        }
        if !twelve_nonnegative(&item.monthly_kwh) {
            issues.push(issue(
                "monthly_values_invalid",
                format!("{path}.monthlyKwh"),
            ));
        } else if !item.monthly_kwh.iter().sum::<f64>().is_finite() {
            issues.push(issue(
                "annual_energy_overflow",
                format!("{path}.monthlyKwh"),
            ));
        }
        if item.source_reference.trim().is_empty() {
            issues.push(issue(
                "source_reference_required",
                format!("{path}.sourceReference"),
            ));
        }
    }
    if aggregate_declared_energy_overflows(
        input
            .on_site_production
            .iter()
            .map(|item| &item.monthly_kwh),
    ) {
        issues.push(issue("annual_energy_overflow", "onSiteProduction"));
    }
    match (
        heat_pump_generator(input).heat_pump(),
        &input.heat_pump_renewable,
    ) {
        (Some((forfait, source_system)), evidence) => {
            if source_system != SourceSystem::Individual
                && input.external_supply.collective_heat_pump_source.is_none()
            {
                // 5.20/9.6.8.1.1.2.3: the source needs its class and evidence.
                issues.push(issue(
                    "collective_heat_pump_source_data_required",
                    "externalSupply.collectiveHeatPumpSource",
                ));
            }
            match evidence {
                None => issues.push(issue(
                    "heat_pump_renewable_evidence_required",
                    "heatPumpRenewable",
                )),
                Some(evidence) => {
                    if evidence.source_reference.trim().is_empty() {
                        issues.push(issue(
                            "source_reference_required",
                            "heatPumpRenewable.sourceReference",
                        ));
                    }
                    let source = forfait.source;
                    if evidence.combined_outdoor_and_exhaust_air {
                        // Table 9.27 footnote c: the outdoor-air row applies.
                        if source != TableSource::OutdoorAir || evidence.exhaust_air_source {
                            issues.push(issue(
                                "heat_pump_source_contradiction",
                                "heatPumpRenewable.combinedOutdoorAndExhaustAir",
                            ));
                        }
                    } else if evidence.outdoor_air_heat_fraction.is_some() {
                        issues.push(issue(
                            "outdoor_air_fraction_without_combined_source",
                            "heatPumpRenewable.outdoorAirHeatFraction",
                        ));
                    }
                    if let Some(fraction) = evidence.outdoor_air_heat_fraction {
                        if !(0.0..=1.0).contains(&fraction) {
                            issues.push(issue(
                                "outdoor_air_fraction_invalid",
                                "heatPumpRenewable.outdoorAirHeatFraction",
                            ));
                        }
                        if evidence
                            .outdoor_air_fraction_reference
                            .as_deref()
                            .map_or(true, |value| value.trim().is_empty())
                        {
                            issues.push(issue(
                                "source_reference_required",
                                "heatPumpRenewable.outdoorAirFractionReference",
                            ));
                        }
                    }
                    let exhaust_expected = source == TableSource::ExhaustAir;
                    let warm_source = matches!(
                        source,
                        TableSource::Collective20To40C | TableSource::CollectiveAtLeast40C
                    );
                    if evidence.exhaust_air_source != exhaust_expected
                        || (warm_source && evidence.source_below_20_c)
                    {
                        issues.push(issue(
                            "heat_pump_source_contradiction",
                            "heatPumpRenewable.exhaustAirSource",
                        ));
                    }
                }
            }
        }
        (None, evidence) => match (heat_pump_generator(input).annex_q(), evidence) {
            (Some(generator), None) => {
                let _ = generator;
                issues.push(issue(
                    "heat_pump_renewable_evidence_required",
                    "heatPumpRenewable",
                ));
            }
            (Some(generator), Some(evidence)) => {
                if evidence.source_reference.trim().is_empty() {
                    issues.push(issue(
                        "source_reference_required",
                        "heatPumpRenewable.sourceReference",
                    ));
                }
                // 5.31/5.32 against the annex Q source.
                let source = generator.heat_pump.source;
                let consistent = match source {
                    AnnexQSource::ExhaustAirWater => {
                        evidence.exhaust_air_source && !evidence.combined_outdoor_and_exhaust_air
                    }
                    AnnexQSource::CombinedAirWater => {
                        evidence.combined_outdoor_and_exhaust_air && !evidence.exhaust_air_source
                    }
                    _ => !evidence.exhaust_air_source && !evidence.combined_outdoor_and_exhaust_air,
                };
                if !consistent {
                    issues.push(issue(
                        "heat_pump_source_contradiction",
                        "heatPumpRenewable.exhaustAirSource",
                    ));
                }
                if let Some(fraction) = evidence.outdoor_air_heat_fraction {
                    if !(0.0..=1.0).contains(&fraction) {
                        issues.push(issue(
                            "outdoor_air_fraction_invalid",
                            "heatPumpRenewable.outdoorAirHeatFraction",
                        ));
                    }
                }
            }
            // Gas-driven heat pumps (tables 9.27/9.29) also need 5.31 evidence.
            (None, Some(evidence)) if heat_pump_generator(input).has_gas_heat_pump() => {
                if evidence.source_reference.trim().is_empty() {
                    issues.push(issue(
                        "source_reference_required",
                        "heatPumpRenewable.sourceReference",
                    ));
                }
            }
            (None, None) if heat_pump_generator(input).has_gas_heat_pump() => {
                issues.push(issue(
                    "heat_pump_renewable_evidence_required",
                    "heatPumpRenewable",
                ));
            }
            (None, Some(_)) => {
                issues.push(issue(
                    "heat_pump_evidence_without_heat_pump",
                    "heatPumpRenewable",
                ));
            }
            (None, None) => {}
        },
    }
}

fn lighting_context(input: &BuildingPerformanceInput) -> LightingContext {
    let window_area: f64 = input
        .zone_inputs()
        .into_iter()
        .flat_map(|zone| zone.windows.iter())
        .map(|window| window.area_m2)
        .sum();
    LightingContext {
        total_usable_floor_area_m2: input.total_usable_floor_area_m2,
        total_window_area_m2: window_area,
    }
}

/// 7.28: replace `UtilityLighting::Chapter14` by the internal gain of the
/// zone's chapter 14 lighting, when that lighting is valid.
fn with_lighting_gains(input: &BuildingPerformanceInput) -> SpaceHeatingChainInput {
    lighting_gains_for(input, input.space_heating.clone())
}

/// 7.28: chapter 14 lighting gains for the zones of one heating chain.
fn lighting_gains_for(
    input: &BuildingPerformanceInput,
    mut chain: SpaceHeatingChainInput,
) -> SpaceHeatingChainInput {
    let context = lighting_context(input);
    let resolve = |demand: &mut MonthlyDemandInput| {
        if let InternalGains::Utility { lighting, .. } = &mut demand.internal_gains {
            if matches!(lighting, UtilityLighting::Chapter14) {
                let zone = input
                    .lighting
                    .iter()
                    .find(|item| item.zone_id == demand.zone_id);
                if let Some(zone) = zone {
                    if let Ok(result) =
                        assess_zone_lighting(zone, demand.usable_floor_area_m2, context)
                    {
                        *lighting = UtilityLighting::Resolved {
                            gain_w: result.internal_gain_w,
                        };
                    }
                }
            }
        }
    };
    resolve(&mut chain.demand);
    for zone in &mut chain.additional_zones {
        resolve(&mut zone.demand);
    }
    chain
}

/// One month of 13.184.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HotWaterFromHeatingMonth {
    pub month: u8,
    /// `E_W;gen;in;conv;hj / (E_W;gen;in;conv;hj + Q_H;nod;in)`; the node
    /// input already contains the hot-water load, so the note to 13.184
    /// drops it from the denominator.
    pub share: f64,
    pub natural_gas_kwh: f64,
    pub oil_kwh: f64,
    pub biomass_kwh: f64,
    pub district_heat_kwh: f64,
    pub electricity_kwh: f64,
}

/// The 13.184 share `E_W;gen;in;conv;hj / (E_W;gen;in;conv;hj + Q_H;nod;in)`
/// of one chain month; 0 without a hot-water load on the heating system.
fn combi_hot_water_share(row: &crate::space_heating_chain::ChainMonth) -> f64 {
    if row.hot_water_load_kwh > 0.0 && row.generator_output_kwh > 0.0 {
        (row.hot_water_load_kwh / row.generator_output_kwh).min(1.0)
    } else {
        0.0
    }
}

/// 13.184 for each month with a hot-water load on the heating system.
fn hot_water_from_heating(heating: &SpaceHeatingChainAssessment) -> Vec<HotWaterFromHeatingMonth> {
    if heating
        .monthly
        .iter()
        .all(|row| row.hot_water_load_kwh <= 0.0)
    {
        return Vec::new();
    }
    heating
        .monthly
        .iter()
        .map(|row| {
            let share = combi_hot_water_share(row);
            HotWaterFromHeatingMonth {
                month: row.month,
                share,
                natural_gas_kwh: share * row.natural_gas_kwh,
                oil_kwh: share * row.oil_kwh,
                biomass_kwh: share
                    * (row.biomass_kwh + row.biomass_class_a_kwh + row.biomass_class_c_kwh),
                district_heat_kwh: share * row.district_heat_kwh,
                electricity_kwh: share * row.generator_electricity_kwh,
            }
        })
        .collect()
}

/// Inputs of the final hot-water run from the space-heating chain:
/// the gas of the space-heating generator for PFHRD (13.156a, taken as the
/// combi appliance) and the chapter 11 flows and extract temperatures for
/// mixed-air heat pumps (13.153h/i; `ϑ_ETA;dis;out` as the zone's levelled
/// heating setpoint, ducts inside the thermal zone).
/// 13.156a: the heating gas belongs to the combi only when a gas boiler
/// heats the building (the PFHRD-tested combi appliance).
fn heating_by_gas_boiler(generator: &Generator) -> bool {
    match generator {
        Generator::GasBoiler(_) => true,
        Generator::ProductBoiler(boiler) => {
            boiler.boiler.fuel == crate::annex_m::BoilerFuel::NaturalGas
        }
        _ => false,
    }
}

fn hot_water_extras(
    input: &BuildingPerformanceInput,
    heating: &SpaceHeatingChainAssessment,
) -> crate::domestic_hot_water::HotWaterExtras {
    let zones: Vec<&crate::monthly_demand::MonthlyDemandAssessment> =
        std::iter::once(&heating.demand)
            .chain(&heating.additional_zone_demands)
            .collect();
    let mut flow = [0.0; 12];
    let mut weighted = [0.0; 12];
    let mut any = false;
    for zone in &zones {
        let Some(ventilation) = &zone.ventilation else {
            continue;
        };
        if ventilation.months.len() != 12 || zone.monthly.len() != 12 {
            continue;
        }
        any = true;
        for index in 0..12 {
            let q = ventilation.months[index]
                .heating
                .required_outdoor_air_m3_per_h;
            flow[index] += q;
            weighted[index] += q * zone.monthly[index].heating.setpoint_c;
        }
    }
    // §13.8.4.8 (p. 650): a micro-CHP that heats and makes hot water.
    let combi_chp =
        input
            .space_heating
            .generator
            .micro_chp()
            .filter(|_| heating.monthly.len() == 12)
            .filter(|_| {
                hot_water_system_list(input).into_iter().any(|(system, _)| {
                    std::iter::once(&system.generator)
                    .chain(system.additional_generators.iter().map(|unit| &unit.generator))
                    .any(|generator| {
                        matches!(generator, crate::domestic_hot_water::HotWaterGenerator::Chp(chp)
                            if chp.also_space_heating && chp.method1.is_some())
                    })
                })
            })
            .map(|product| crate::domestic_hot_water::CombiChpHeating {
                product: product.clone(),
                thermal_output_kwh: std::array::from_fn(|index| {
                    heating.monthly[index].chp_thermal_output_kwh
                }),
                operating_hours: std::array::from_fn(|index| {
                    heating.monthly[index].chp_operating_hours
                }),
            });
    crate::domestic_hot_water::HotWaterExtras {
        combi_chp,
        combi_space_heating_gas_kwh: heating
            .annual_natural_gas_kwh
            .filter(|gas| *gas > 0.0)
            .filter(|_| heating_by_gas_boiler(&input.space_heating.generator)),
        mixed_air: any.then(|| crate::domestic_hot_water::MixedAirVentilation {
            required_outdoor_air_m3_per_h: flow,
            extract_air_c: std::array::from_fn(|index| {
                if flow[index] > 0.0 {
                    weighted[index] / flow[index]
                } else {
                    20.0
                }
            }),
        }),
    }
}

/// Replaces the chain's micro-CHP input, electricity and generator auxiliary
/// energy by the heating share of the joint combi evaluation. The heating
/// need and its 9.7 recoverable losses keep the chain's own values.
fn apply_combi_chp_heating(
    heating: &mut SpaceHeatingChainAssessment,
    shares: &[crate::domestic_hot_water::CombiChpHeatingMonth],
    fuel: crate::micro_chp::MicroChpFuel,
) {
    for (row, share) in heating.monthly.iter_mut().zip(shares) {
        if row.chp_thermal_output_kwh <= 0.0 && share.input_kwh <= 0.0 {
            continue;
        }
        let delta = share.input_kwh - row.chp_input_kwh;
        match fuel {
            crate::micro_chp::MicroChpFuel::NaturalGas => row.natural_gas_kwh += delta,
            crate::micro_chp::MicroChpFuel::Oil => row.oil_kwh += delta,
        }
        row.chp_input_kwh = share.input_kwh;
        row.chp_electricity_kwh = share.electricity_kwh;
        if let (Some(total), Some(auxiliary)) = (row.auxiliary_electricity_kwh, share.auxiliary_kwh)
        {
            row.auxiliary_electricity_kwh =
                Some(total - row.chp_generator_auxiliary_kwh + auxiliary);
            row.chp_generator_auxiliary_kwh = auxiliary;
        }
    }
    let sum = |field: fn(&crate::space_heating_chain::ChainMonth) -> f64| {
        heating.monthly.iter().map(field).sum::<f64>()
    };
    if heating.annual_natural_gas_kwh.is_some() {
        heating.annual_natural_gas_kwh = Some(sum(|row| row.natural_gas_kwh));
    }
    if heating.annual_auxiliary_electricity_kwh.is_some() {
        heating.annual_auxiliary_electricity_kwh =
            Some(sum(|row| row.auxiliary_electricity_kwh.unwrap_or(0.0)));
    }
}

/// Area-weighted `ϑ_int;set;H;zi,mi` (7.76) of the chain's zones.
fn levelled_setpoint(
    input: &BuildingPerformanceInput,
    heating: &SpaceHeatingChainAssessment,
) -> Option<[f64; 12]> {
    let areas = input
        .zone_inputs()
        .into_iter()
        .map(|zone| zone.usable_floor_area_m2);
    let zones: Vec<(&crate::monthly_demand::MonthlyDemandAssessment, f64)> =
        std::iter::once(&heating.demand)
            .chain(&heating.additional_zone_demands)
            .zip(areas)
            .filter(|(zone, _)| zone.monthly.len() == 12)
            .collect();
    let area: f64 = zones.iter().map(|(_, area)| area).sum();
    (area > 0.0).then(|| {
        std::array::from_fn(|index| {
            zones
                .iter()
                .map(|(zone, area)| zone.monthly[index].heating.setpoint_c * area)
                .sum::<f64>()
                / area
        })
    })
}

/// 13.148/13.149 for 11.2.2.1.2: the flow `q_ve;hp;W;zi;mi` and time
/// fraction `f_W;t;hp-on;mi` of an exhaust-air heat pump for hot water fill
/// empty overventilation fields of the zones with a chapter 11 input. A
/// hot-water-only heat pump (`f_combi = 0`) also creates the
/// overventilation when the zone has none. The hot water does not depend
/// on the ventilation, so it is assessed first and the chain follows.
fn apply_exhaust_air_hot_water(
    result: &HotWaterAssessment,
    total_area: f64,
    chain: &mut SpaceHeatingChainInput,
) {
    let Some(exhaust) = &result.exhaust_air else {
        return;
    };
    // Q.5.3 derives f_H;t;hp-on for the primary zone of an annex Q chain.
    let annex_q = matches!(
        chain.generator,
        crate::space_heating_chain::Generator::HeatPumpAnnexQ(_)
    );
    let apply = |demand: &mut MonthlyDemandInput, primary: bool| {
        let area = demand.usable_floor_area_m2;
        let Some(ventilation) = demand.ventilation.as_mut() else {
            return;
        };
        // 11.22: q_V;ODA;req without overventilation.
        let mut plain = ventilation.clone();
        plain.overventilation = None;
        let Ok(base) = crate::ventilation::calculate_ventilation(&plain) else {
            return;
        };
        let required: Vec<f64> = base
            .months
            .iter()
            .map(|month| month.heating.required_outdoor_air_m3_per_h)
            .collect();
        if required.len() != 12 {
            return;
        }
        let share = area / total_area;
        // 13.148a with a declared flow, else 13.148 for a hot-water-only
        // heat pump; a combi heat pump needs the declaration.
        let flow: Option<Vec<f64>> = match exhaust.declared_flow_m3_per_h {
            Some(declared) => Some(
                required
                    .iter()
                    .map(|q| (declared * share).max(*q))
                    .collect(),
            ),
            None if exhaust.hot_water_only => Some(
                required
                    .iter()
                    .map(|q| ((44.0 * share).max(area * 0.44) * 3.6).max(*q))
                    .collect(),
            ),
            None => None,
        };
        match ventilation.overventilation.as_mut() {
            Some(over) => {
                if over.hot_water_time_fraction.is_empty() {
                    over.hot_water_time_fraction = exhaust.time_fraction.clone();
                }
                if over.hot_water_flow_m3_per_h.is_empty() {
                    if let Some(flow) = flow {
                        over.hot_water_flow_m3_per_h = flow;
                    }
                }
            }
            None => {
                // A combi heat pump also carries f_W and q_W into chapter 11
                // (11.23); without a declared flow its hot-water flow is the
                // required flow itself. On an annex Q chain the heating
                // fraction stays empty, so Q.5.3 derives it.
                let flow = flow.unwrap_or_else(|| required.clone());
                ventilation.overventilation = Some(crate::ventilation::Overventilation {
                    heating_time_fraction: if !exhaust.hot_water_only && annex_q && primary {
                        Vec::new()
                    } else {
                        vec![0.0; 12]
                    },
                    hot_water_time_fraction: exhaust.time_fraction.clone(),
                    heating_flow_m3_per_h: None,
                    heating_area_share: 1.0,
                    hot_water_flow_m3_per_h: flow,
                    source_reference: "NTA 8800 13.148/13.149".into(),
                });
            }
        }
    };
    apply(&mut chain.demand, true);
    for zone in &mut chain.additional_zones {
        apply(&mut zone.demand, false);
    }
}

/// 7.29 with 13.13/13.14: an empty `hotWaterRecoverableKwh` of a utility
/// zone takes the recoverable hot-water losses of the building's system,
/// split by usable floor area, when that system is valid.
fn with_hot_water_gains(
    input: &BuildingPerformanceInput,
    context: HotWaterContext,
    chain: SpaceHeatingChainInput,
) -> SpaceHeatingChainInput {
    hot_water_gains_for(input, context, chain, true)
}

/// The hot-water couplings of one heating chain. Only the main heating
/// system takes the node terms (13.185, solar combi 9.2.3.4, exhaust air);
/// every system takes its share of the 7.29 gains.
fn hot_water_gains_for(
    input: &BuildingPerformanceInput,
    context: HotWaterContext,
    mut chain: SpaceHeatingChainInput,
    main: bool,
) -> SpaceHeatingChainInput {
    let systems = hot_water_system_list(input);
    if systems.is_empty()
        || systems
            .iter()
            .any(|(system, path)| !validate_hot_water(system, context, path).is_empty())
    {
        return chain;
    }
    let Ok(Some(result)) = assess_hot_water_systems(
        input,
        context,
        &crate::domestic_hot_water::HotWaterExtras::default(),
    ) else {
        return chain;
    };
    // 7.29: the recoverable hot-water losses are spread over the zones of
    // all heating systems by usable area.
    let total_area: f64 = input
        .zone_inputs()
        .into_iter()
        .map(|demand| demand.usable_floor_area_m2)
        .sum();
    if total_area <= 0.0 {
        return chain;
    }
    if !main {
        fill_hot_water_gains(&result, total_area, &mut chain);
        return chain;
    }
    // 13.185: hot water made with heat from the space-heating system.
    if result
        .months
        .iter()
        .any(|month| month.heating_system_load_kwh > 0.0)
    {
        chain.hot_water_load_kwh = result
            .months
            .iter()
            .map(|month| month.heating_system_load_kwh)
            .collect();
    }
    apply_exhaust_air_hot_water(&result, total_area, &mut chain);
    // 9.2.3.4: solar combi systems supply the space-heating node.
    if result
        .months
        .iter()
        .any(|month| month.solar_space_heating_kwh > 0.0)
    {
        chain.solar_heating_kwh = result
            .months
            .iter()
            .map(|month| month.solar_space_heating_kwh)
            .collect();
    }
    fill_hot_water_gains(&result, total_area, &mut chain);
    chain
}

/// 7.29 Φ_int;WA for utility zones: the recoverable hot-water losses by
/// usable-area share of the building.
fn fill_hot_water_gains(
    result: &HotWaterAssessment,
    total_area: f64,
    chain: &mut SpaceHeatingChainInput,
) {
    let fill = |demand: &mut MonthlyDemandInput| {
        let share = demand.usable_floor_area_m2 / total_area;
        if let InternalGains::Utility {
            hot_water_recoverable_kwh,
            ..
        } = &mut demand.internal_gains
        {
            if hot_water_recoverable_kwh.is_empty() {
                *hot_water_recoverable_kwh = result
                    .months
                    .iter()
                    .map(|month| month.recoverable_loss_kwh * share)
                    .collect();
            }
        }
    };
    fill(&mut chain.demand);
    for zone in &mut chain.additional_zones {
        fill(&mut zone.demand);
    }
}

/// Chapter 5 for one building, in the edition of `input.normVersion`.
/// Results of an edition other than 2025+C1:2026 are not registrable.
pub fn assess_building_performance(
    input: &BuildingPerformanceInput,
) -> BuildingPerformanceAssessment {
    norm_versions::with_version(input.norm_version, || {
        let mut assessment = assess_in_edition(input);
        if !norm_versions::profile().indicators_2025 {
            // 5.3.3–5.3.5, 5.6.4, 5.9 and annex AB are new in 2025+C1.
            assessment.chapter5 = None;
            assessment.final_energy_by_carrier.clear();
            assessment.annual_final_energy_kwh = None;
            assessment.annual_final_energy_eed_kwh = None;
            assessment.annual_zeb_primary_total_kwh = None;
            assessment.zeb_primary_total_indicator_kwh_per_m2 = None;
            assessment.annual_zeb_co2_kg = None;
        }
        assessment
    })
}

fn assess_in_edition(input: &BuildingPerformanceInput) -> BuildingPerformanceAssessment {
    let fingerprint =
        input_fingerprint(&serde_json::to_value(input).expect("typed input serializes"));
    // The chain input with chapter 14 lighting (7.28) and hot-water (7.29)
    // gains filled in; TOjuli uses the same zone inputs.
    let mut hot_water_context = hot_water_context(input);
    let mut chain_input =
        with_hot_water_gains(input, hot_water_context, with_lighting_gains(input));
    // Annex V (V.1): hot water of heat pumps on the same regenerated source.
    let regeneration_water = regeneration_hot_water(input, hot_water_context);
    if chain_input.regeneration_hot_water.is_none() {
        chain_input.regeneration_hot_water = regeneration_water;
    }
    let mut heating = assess_space_heating_chain(&chain_input);
    // 13.7.2.2.3: solar combi systems need the node output of a run without
    // solar gains; the second run takes their node gain (9.2.3.4).
    let combi = hot_water_system_list(input).into_iter().any(|(system, _)| {
        system
            .solar
            .iter()
            .any(|heater| heater.solar_use != crate::solar_thermal::SolarUse::WaterHeating)
    });
    let standalone_needed = !input.space_heating_solar.is_empty();
    // 13.26/13.58: circulation and vessel losses (and with them the 7.29
    // gains) use the levelled ϑ_int;set;H;zi,mi of 7.9.4, which does not
    // depend on the internal gains; the first run supplies it.
    let levelled = levelled_setpoint(input, &heating);
    let levelling_matters = !hot_water_system_list(input).is_empty()
        && levelled.is_some()
        && hot_water_context.levelled_setpoint_c != levelled;
    hot_water_context.levelled_setpoint_c = levelled;
    let mut standalone_solar = None;
    let mut standalone_solar_issue = None;
    if combi || standalone_needed || levelling_matters {
        let space_heating = solar_space_heating(input, &heating);
        if combi {
            hot_water_context.space_heating = space_heating;
        }
        chain_input = with_hot_water_gains(input, hot_water_context, with_lighting_gains(input));
        if chain_input.regeneration_hot_water.is_none() {
            chain_input.regeneration_hot_water = regeneration_water;
        }
        if standalone_needed
            && crate::domestic_hot_water::validate_standalone_solar(
                &input.space_heating_solar,
                "spaceHeatingSolar",
            )
            .is_empty()
        {
            if let Some(space_heating) = space_heating {
                let mut context = hot_water_context;
                context.space_heating = Some(space_heating);
                match crate::domestic_hot_water::assess_standalone_solar(
                    &input.space_heating_solar,
                    context,
                    "spaceHeatingSolar",
                ) {
                    Ok(result) => {
                        // 9.2.3.4: the node gain adds to that of solar combis.
                        let mut node = chain_input.solar_heating_kwh.clone();
                        node.resize(12, 0.0);
                        for (value, add) in node.iter_mut().zip(&result.space_heating_kwh) {
                            *value += add;
                        }
                        chain_input.solar_heating_kwh = node;
                        // 13.68 Q_H;sol;ls;rbl into 7.3–7.8.
                        chain_input.solar_recoverable_kwh = result.recoverable_kwh.clone();
                        standalone_solar = Some(result);
                    }
                    Err(error) => standalone_solar_issue = Some(error),
                }
            }
        }
        heating = assess_space_heating_chain(&chain_input);
    }
    let mut issues: Vec<PerformanceIssue> = heating
        .issues
        .iter()
        .map(|item| issue(item.code, format!("spaceHeating.{}", item.path)))
        .collect();
    // §9.2/5.20: further heating systems run as their own chains and are
    // combined; every later step sees the building total.
    let mut others = Vec::with_capacity(input.additional_heating_systems.len());
    let mut extra_chains = Vec::with_capacity(input.additional_heating_systems.len());
    for (index, system) in input.additional_heating_systems.iter().enumerate() {
        let chain = hot_water_gains_for(
            input,
            hot_water_context,
            lighting_gains_for(input, system.clone()),
            false,
        );
        let assessed = assess_space_heating_chain(&chain);
        extra_chains.push(chain);
        issues.extend(assessed.issues.iter().map(|item| {
            issue(
                item.code,
                format!("additionalHeatingSystems[{index}].{}", item.path),
            )
        }));
        others.push(assessed);
    }
    // Per-system heat pumps (5.20/5.31, 10.84) and the main system for
    // annex V before the systems are summed.
    let mut heat_pump_systems: Vec<_> = system_heat_pump(&chain_input.generator, &heating)
        .into_iter()
        .collect();
    for (system, assessed) in input.additional_heating_systems.iter().zip(&others) {
        heat_pump_systems.extend(system_heat_pump(&system.generator, assessed));
    }
    let mut main_heating = heating.clone();
    let mut heating = combine_heating_systems(heating, others);
    heating.heat_pump_systems = heat_pump_systems;
    validate(input, &mut issues);
    validate_edition(input, &mut issues);
    validate_heating_systems(input, &mut issues);
    if let Some(error) = standalone_solar_issue {
        issues.push(issue(error.code, error.path));
    }

    let mut carriers = Vec::new();
    let mut balance = Vec::new();
    let mut services = ServiceEnergyBreakdown::default();
    let mut totals = None;
    let cooling = if issues.is_empty() {
        cooling_assessment(input, &heating)
    } else {
        None
    };
    let lighting: Vec<ZoneLightingResult> = if issues.is_empty() {
        let context = lighting_context(input);
        let zones = input.zone_inputs();
        // Validated above, so every zone resolves; a refused zone is skipped.
        input
            .lighting
            .iter()
            .filter_map(|zone| {
                let area = zones
                    .iter()
                    .find(|item| item.zone_id == zone.zone_id)?
                    .usable_floor_area_m2;
                assess_zone_lighting(zone, area, context).ok()
            })
            .collect()
    } else {
        Vec::new()
    };
    // 13.69/13.137b: the levelled setpoint of 7.76 from the chain's demand.
    hot_water_context.levelled_setpoint_c = levelled_setpoint(input, &heating);
    let extras = hot_water_extras(input, &heating);
    // Table V.1 c_source and W.3 Q_C;HP;si;mi for the hot-water systems.
    // Annex V belongs to the regenerated (main) system only.
    let coupled = regeneration_source_correction(input, &chain_input, &main_heating);
    let coupled_input = coupled_hot_water_input(input, coupled, cooling.as_ref());
    let hot_water_input = coupled_input.as_ref().unwrap_or(input);
    let hot_water = if issues.is_empty() {
        match assess_hot_water_systems(hot_water_input, hot_water_context, &extras) {
            Ok(Some(mut result)) => {
                if let Some(fit) = &input.hot_water_need_fit {
                    fit_hot_water_need(&mut result, fit.annual_need_kwh);
                }
                Some(result)
            }
            Ok(None) => None,
            Err(error) => {
                issues.push(issue(error.code, error.path));
                None
            }
        }
    } else {
        None
    };
    // §13.8.4.8 (p. 650): the combi micro-CHP's joint input replaces the
    // chain's own heating booking with its heating share.
    if let (Some(result), Some(product)) = (&hot_water, input.space_heating.generator.micro_chp()) {
        if let Some(shares) = &result.combi_chp_heating {
            apply_combi_chp_heating(&mut heating, shares, product.fuel);
            apply_combi_chp_heating(&mut main_heating, shares, product.fuel);
        }
    }
    // 13.184 per system: only the main system carries the hot-water load.
    let hot_water_from_heating = hot_water_from_heating(&main_heating);
    let mut warnings = result_warnings(input, &heating, cooling.as_ref(), hot_water.as_ref());
    warnings.extend(function_area_warnings(input));
    let mut external = resolve_external(input, &mut issues);
    // Annex P warnings (P.27 with a renewable fuel, cold-network gains).
    warnings.extend(
        [
            &external.heating,
            &external.hot_water,
            &external.cooling,
            &external.heat_pump_source,
        ]
        .into_iter()
        .flatten()
        .flat_map(|result| &result.warnings)
        .map(|item| issue(item.code, item.path.clone())),
    );
    let mut forfait_totals = None;
    if issues.is_empty() {
        totals = Some(compute(
            input,
            &heating,
            &main_heating,
            cooling.as_ref(),
            hot_water.as_ref(),
            standalone_solar.as_ref(),
            &lighting,
            external.declared,
            &mut carriers,
            &mut balance,
            &mut services,
        ));
        if external.quality_declaration_used {
            // §5.3.1: EwePTot;EMGforf and RERPrenTot;EMGforf.
            forfait_totals = Some(compute(
                input,
                &heating,
                &main_heating,
                cooling.as_ref(),
                hot_water.as_ref(),
                standalone_solar.as_ref(),
                &lighting,
                external.forfait,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut ServiceEnergyBreakdown::default(),
            ));
        }
    }
    external.forfait_primary_fossil_kwh = forfait_totals.map(|item| item.fossil);
    external.forfait_renewable_primary_kwh = forfait_totals.map(|item| item.renewable);
    external.forfait_co2_kg = forfait_totals.map(|item| item.co2_kg);
    let mut indicators = None;
    if let Some(Totals {
        fossil,
        renewable,
        need,
        need_from_fixed_c1,
        ..
    }) = totals
    {
        let mut scenarios = vec![AnnualScenario {
            kind: if forfait_totals.is_some() {
                ScenarioKind::EmgDeclaration
            } else {
                ScenarioKind::Ordinary
            },
            annual_primary_fossil_kwh: fossil,
            annual_renewable_kwh: renewable,
            source_reference: "derived by building_performance".into(),
        }];
        if let Some(forfait) = forfait_totals {
            scenarios.push(AnnualScenario {
                kind: ScenarioKind::EmgForfait,
                annual_primary_fossil_kwh: forfait.fossil,
                annual_renewable_kwh: forfait.renewable,
                source_reference: "derived by building_performance (tables 5.2–5.4)".into(),
            });
        }
        let mut result = assess_indicators_draft(&IndicatorsDraftInput {
            calculation_scope: input.calculation_scope,
            total_usable_floor_area_m2: input.total_usable_floor_area_m2,
            area_source_reference: input.area_source_reference.clone(),
            annual_need_c1_kwh: need,
            need_source_reference: "derived by monthly_demand".into(),
            scenarios,
        });
        issues.extend(
            result
                .issues
                .iter()
                .map(|item| issue(item.code, format!("indicators.{}", item.path))),
        );
        // §5.4: BENG 1 only from the fixed C1 ventilation run; E_H+C;nd with
        // the supplied ventilation stays in the chapter 5 block.
        if !(input.demand_uses_fixed_c1_ventilation || need_from_fixed_c1) {
            result.need_indicator_kwh_per_m2_year = None;
        }
        indicators = Some(result);
    }
    let valid = issues.is_empty();
    if !valid {
        carriers.clear();
        balance.clear();
        services = ServiceEnergyBreakdown::default();
    }
    let scenario = indicators
        .as_ref()
        .filter(|_| valid)
        .and_then(|result| result.scenarios.first());
    // Omgevingsregeling art. 5.11 lid 4: a dwelling label uses the forfait values
    // for area measures (EMGforf); art. 3 lid 3 (p. 5): a utility label uses
    // the quality declarations, the first scenario. BENG and Bbl stay on the
    // first scenario.
    let label_scenario = match input.calculation_scope {
        CalculationScope::Residential => indicators
            .as_ref()
            .filter(|_| valid)
            .and_then(|result| {
                result
                    .scenarios
                    .iter()
                    .find(|item| item.kind == ScenarioKind::EmgForfait)
            })
            .or(scenario),
        CalculationScope::Utility => scenario,
    };
    // 5.3 with EPTot < 0: RER exceeds 100 %; literal, but worth a look.
    if scenario
        .and_then(|item| item.renewable_share_percent)
        .is_some_and(|value| value > 100.0)
    {
        warnings.push(issue(
            "renewable_share_above_100_negative_primary_fossil",
            "indicators.scenarios[0].renewableSharePercent",
        ));
    }
    // §5.3.2 (p. 75–76): the standard voor woningisolatie needs the
    // construction year of the dwelling. An older edition reports no
    // chapter 5 block (see `assess_building_performance`), so no standard.
    if valid
        && norm_versions::profile().indicators_2025
        && matches!(input.calculation_scope, CalculationScope::Residential)
        && dwelling_count(input) == Some(1)
        && input.construction_year.is_none()
    {
        warnings.push(issue(
            "standard_insulation_construction_year_missing",
            "constructionYear",
        ));
    }
    let totals = totals.filter(|_| valid);
    let need_from_fixed_c1 = totals.is_some_and(|item| item.need_from_fixed_c1);
    let need_indicator = indicators
        .as_ref()
        .filter(|_| valid && (input.demand_uses_fixed_c1_ventilation || need_from_fixed_c1))
        .and_then(|result| result.need_indicator_kwh_per_m2_year);
    // Bbl 4.149 paragraph 4: capacity weighted by usable floor area.
    let zone_demands = || input.zone_inputs().into_iter();
    let heating_capacity = {
        let assessed = std::iter::once(&heating.demand).chain(&heating.additional_zone_demands);
        let mut weighted = 0.0;
        let mut area = 0.0;
        for (demand, zone) in assessed.zip(zone_demands()) {
            weighted += demand
                .specific_heat_capacity_kj_per_m2k
                .unwrap_or(f64::INFINITY)
                * zone.usable_floor_area_m2;
            area += zone.usable_floor_area_m2;
        }
        if area > 0.0 {
            weighted / area
        } else {
            f64::INFINITY
        }
    };
    let residential = matches!(input.calculation_scope, CalculationScope::Residential);
    // a_C;red follows the zone's usage function (monthly_demand, 7.74/7.75).
    let tojuli: Vec<TojuliAssessment> = if valid {
        std::iter::once(&chain_input)
            .chain(&extra_chains)
            .flat_map(|chain| {
                std::iter::once(&chain.demand)
                    .chain(chain.additional_zones.iter().map(|zone| &zone.demand))
            })
            .enumerate()
            .map(|(zone_index, zone)| {
                assess_tojuli(
                    zone,
                    TojuliOptions {
                        residential,
                        // §10.2: only zones a calculated system serves (or
                        // every zone with declared cooling) are cooled.
                        active_cooling: input
                            .active_cooling
                            .as_ref()
                            .filter(|_| !input.has_cooling() || input.zone_cooled(&zone.zone_id)),
                        // 10.6 per zone, July.
                        booster_heat_pump_july_kwh: cooling
                            .as_ref()
                            .map_or(0.0, |item| item.zone_booster_extraction_kwh[zone_index][6]),
                        // §5.7.2 step B: July recoverable losses of the zone.
                        heating_recoverable_july_kwh: heating
                            .zone_recoverable_losses
                            .iter()
                            .find(|item| item.zone_id == zone.zone_id)
                            .and_then(|item| item.monthly_kwh.get(6).copied())
                            .unwrap_or(0.0),
                        // Q_C;ls;rbl: chapter 10 has no recoverable cooling
                        // losses (L_C;zi = 0, pump heat goes to the load).
                        cooling_recoverable_july_kwh: 0.0,
                        cooled_zone_count: actively_cooled_zone_ids(input).len(),
                    },
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    // §5.7.1: an insufficient annex AA capacity leaves TOjuli calculated.
    for (index, zone) in tojuli.iter().enumerate() {
        warnings.extend(
            zone.warnings
                .iter()
                .map(|item| issue(item.code, format!("tojuli[{index}].{}", item.path))),
        );
    }
    let tojuli_complete = !tojuli.is_empty()
        && tojuli
            .iter()
            .all(|item| item.status == "calculated_unverified" && item.max_tojuli_k.is_some());
    let tojuli_max = tojuli_complete.then(|| {
        tojuli
            .iter()
            .filter_map(|item| item.max_tojuli_k)
            .fold(0.0_f64, f64::max)
    });
    let bbl_functions: Vec<BblFunctionArea> = if input.bbl_functions.is_empty() {
        input
            .bbl_function
            .map(|function| BblFunctionArea {
                function,
                area_m2: input.total_usable_floor_area_m2,
            })
            .into_iter()
            .collect()
    } else {
        input.bbl_functions.clone()
    };
    let bbl = match (bbl_functions.is_empty(), input.loss_area_m2, scenario) {
        (false, Some(area), Some(item)) => bbl_check_mixed(
            &bbl_functions,
            area / input.total_usable_floor_area_m2,
            heating_capacity,
            need_indicator,
            Some(item.primary_fossil_indicator_kwh_per_m2_year),
            item.renewable_share_percent,
        ),
        _ => None,
    };
    // Condition d of the A0 designation: no gas or oil burnt on site.
    let on_site_fossil_use = carriers
        .iter()
        .any(|item| matches!(item.carrier, "gas" | "oil") && item.used_kwh > 0.0);
    // 5.57/5.58: E_Final per carrier from E_EPus; 5.60 adds the solar yields.
    let mut final_by_carrier: Vec<FinalEnergyCarrier> = Vec::new();
    for row in &carriers {
        match final_by_carrier
            .iter_mut()
            .find(|item| item.carrier == row.carrier)
        {
            Some(item) => item.annual_kwh += row.used_kwh,
            None => final_by_carrier.push(FinalEnergyCarrier {
                carrier: row.carrier,
                annual_kwh: row.used_kwh,
            }),
        }
    }
    let final_energy = totals.is_some().then(|| {
        final_by_carrier
            .iter()
            .map(|item| item.annual_kwh)
            .sum::<f64>()
    });
    let solar_yield: f64 = heating
        .monthly
        .iter()
        .map(|row| row.solar_gain_kwh)
        .sum::<f64>()
        + hot_water.as_ref().map_or(0.0, |result| {
            result
                .months
                .iter()
                .map(|month| month.solar_renewable_kwh)
                .sum::<f64>()
        });
    let area = input.total_usable_floor_area_m2;
    let label_functions: Vec<LabelFunctionArea> = if input.label_functions.is_empty() {
        input
            .label_function
            .map(|function| LabelFunctionArea {
                function,
                area_m2: area,
            })
            .into_iter()
            .collect()
    } else {
        input.label_functions.clone()
    };
    let chapter5 = match (totals, scenario, final_energy) {
        (Some(item), Some(indicator), Some(final_kwh)) => {
            use crate::indicators_draft::ceil_per_area;
            // 5.3b/5.3c and 5.3e/5.3f: Q_nd;net per zone by 7.2 without the
            // recoverable losses, with the actual ventilation.
            let assessed =
                || std::iter::once(&heating.demand).chain(&heating.additional_zone_demands);
            let heating_net: f64 = assessed()
                .map(|zone| {
                    zone.annual_heating_need_without_recoverable_kwh
                        .unwrap_or(0.0)
                })
                .sum();
            let cooling_net: f64 = assessed()
                .map(|zone| {
                    zone.annual_cooling_need_without_recoverable_kwh
                        .unwrap_or(0.0)
                })
                .sum();
            let heating_indicator = ceil_per_area(heating_net, area).unwrap_or(f64::NAN);
            let cooling_indicator = ceil_per_area(cooling_net, area).unwrap_or(f64::NAN);
            // §5.3.2: set per dwelling (N_woon = 1).
            let single_dwelling = dwelling_count(input) == Some(1);
            let standard = match (
                residential && single_dwelling,
                input.construction_year,
                input.loss_area_m2,
            ) {
                (true, Some(year), Some(loss)) => standard_insulation(
                    input.space_heating.demand.dwelling_type
                        == Some(crate::monthly_demand::DwellingType::ApartmentBuilding),
                    year,
                    loss,
                    area,
                ),
                _ => None,
            };
            let standard_post_1945 = match (
                residential && single_dwelling,
                input.construction_year,
                input.loss_area_m2,
            ) {
                (true, Some(year), Some(loss)) => standard_insulation(
                    input.space_heating.demand.dwelling_type
                        == Some(crate::monthly_demand::DwellingType::ApartmentBuilding),
                    year.max(1946),
                    loss,
                    area,
                ),
                _ => None,
            };
            // 5.17–5.19 from E_EPdel per carrier.
            let delivered = |codes: &[&str]| -> f64 {
                carriers
                    .iter()
                    .filter(|row| codes.contains(&row.carrier))
                    .map(|row| row.delivered_kwh)
                    .sum()
            };
            let electricity = delivered(&["el"]);
            let external = delivered(&["dh", "dw", "dc"]) * 3.6 / 1000.0;
            // 5.19a names ci ≠ el, dh; dw and dc are in 5.18a already.
            let other = delivered(&["gas", "oil", "bm"]) * 3.6 / 35.17;
            // Table 5.7 does not exist in NTA 8800:2023 (p. 70–72).
            let renovation = if residential || !norm_versions::profile().renovation_standard {
                None
            } else {
                renovation_standard(&label_functions)
            };
            let ep2 = indicator.primary_fossil_indicator_kwh_per_m2_year;
            Some(ChapterFiveIndicators {
                heating_need_kwh_per_m2: heating_indicator,
                cooling_need_kwh_per_m2: cooling_indicator,
                heating_and_cooling_need_kwh_per_m2: ((heating_indicator + cooling_indicator)
                    * 100.0)
                    .round()
                    / 100.0,
                meets_standard_insulation: standard.map(|limit| heating_indicator <= limit),
                standard_insulation_kwh_per_m2: standard,
                standard_insulation_post_1945_kwh_per_m2: standard_post_1945,
                renewable_indicator_kwh_per_m2: indicator.renewable_indicator_kwh_per_m2_year,
                renewable_indicator_forfait_kwh_per_m2: indicators.as_ref().and_then(|result| {
                    result
                        .scenarios
                        .iter()
                        .find(|item| item.kind == crate::indicators_draft::ScenarioKind::EmgForfait)
                        .map(|item| item.renewable_indicator_kwh_per_m2_year)
                }),
                final_energy_kwh_per_m2: ceil_per_area(final_kwh, area).unwrap_or(f64::NAN),
                final_energy_eed_kwh_per_m2: ceil_per_area(final_kwh + solar_yield, area)
                    .unwrap_or(f64::NAN),
                delivered_electricity_kwh: electricity,
                delivered_electricity_kwh_per_m2: electricity / area,
                delivered_external_gj: external,
                delivered_external_gj_per_m2: external / area,
                delivered_other_m3_aeq: other,
                delivered_other_m3_aeq_per_m2: other / area,
                renewable_by_carrier: item.renewable_by,
                // Gas or oil in the calculation settles it; otherwise the
                // appliances outside the calculation decide.
                locally_carbon_free: if on_site_fossil_use {
                    Some(false)
                } else {
                    input
                        .fossil_appliances_outside_calculation
                        .map(|outside| !outside)
                },
                meets_renovation_standard: renovation.map(|limit| ep2 <= limit),
                renovation_standard_kwh_per_m2: renovation,
            })
        }
        _ => None,
    };
    BuildingPerformanceAssessment {
        status: if valid {
            "calculated_unverified"
        } else {
            "invalid"
        },
        scope: "nta8800_single_zone_building_performance_unverified",
        chapter_5_source: crate::norm_versions::cite(DRAFT_SOURCE),
        target_norm_version: norm_versions::current_label(),
        norm_version: norm_versions::current(),
        registration_eligible: norm_versions::current().registration_eligible(),
        kernel_version: KERNEL_VERSION,
        input_fingerprint: fingerprint,
        final_edition_verified: false,
        reference_verified: false,
        attest_status: "unattested",
        label_available: false,
        annual_zeb_primary_total_kwh: totals.map(|item| item.zeb_primary),
        zeb_primary_total_indicator_kwh_per_m2: totals.and_then(|item| {
            crate::indicators_draft::ceil_per_area(
                item.zeb_primary,
                input.total_usable_floor_area_m2,
            )
        }),
        annual_zeb_co2_kg: totals.map(|item| item.zeb_co2),
        final_energy_by_carrier: final_by_carrier,
        annual_final_energy_kwh: final_energy,
        annual_final_energy_eed_kwh: final_energy.map(|value| value + solar_yield),
        carriers,
        energy_by_service: services,
        electricity_balance: balance,
        annual_primary_fossil_kwh: totals.map(|item| item.fossil),
        annual_renewable_primary_kwh: totals.map(|item| item.renewable),
        annual_heat_pump_ambient_heat_kwh: totals.map(|item| item.ambient),
        annual_heating_and_cooling_need_kwh: totals.map(|item| item.need),
        annual_storage_correction_kwh: totals.map(|item| item.storage_correction),
        annual_co2_kg: totals.map(|item| item.co2_kg),
        co2_kg_per_m2: totals.map(|item| item.co2_kg / input.total_usable_floor_area_m2),
        chapter5,
        need_indicator_kwh_per_m2_year: need_indicator,
        primary_fossil_indicator_kwh_per_m2_year: scenario
            .map(|item| item.primary_fossil_indicator_kwh_per_m2_year),
        renewable_share_percent: scenario.and_then(|item| item.renewable_share_percent),
        label_primary_fossil_indicator_kwh_per_m2_year: label_scenario
            .map(|item| item.primary_fossil_indicator_kwh_per_m2_year),
        label_renewable_share_percent: label_scenario.and_then(|item| item.renewable_share_percent),
        // A maatwerkadvies run with actual-use parameters gives no label.
        indicative_label_class: label_scenario
            .filter(|_| !usage_fit_applied(input))
            .and_then(|item| {
                let ep2 = item.primary_fossil_indicator_kwh_per_m2_year;
                match input.calculation_scope {
                    CalculationScope::Residential => {
                        indicative_label_class(LabelFunction::Residential, ep2)
                    }
                    // §5.3.1: area-weighted bounds for several functions.
                    CalculationScope::Utility => {
                        indicative_label_class_mixed(&label_functions, ep2)
                    }
                }
            }),
        label_source: LABEL_SOURCE,
        tojuli_max_k: tojuli_max,
        // Bbl art. 4.149b sets the TOjuli limit for woonfuncties only.
        tojuli_meets_bbl_limit: tojuli_max
            .filter(|_| matches!(input.calculation_scope, CalculationScope::Residential))
            .map(|value| value <= crate::tojuli::TOJULI_LIMIT_K),
        tojuli,
        a0_check: bbl
            .as_ref()
            .filter(|_| input.permit_application_after_2026_05_29)
            .map(|check| {
                // Art. 5.11 lid 4/5 onder b: for a dwelling the primary fossil
                // energy of the label is computed with forfaitaire values for
                // area measures (the EMG-forfait scenario), and lid 5 onder b
                // tests that value against annex IXa. Utility: art. 5.12 lid 4
                // uses the quality declarations, i.e. the first scenario
                // (label_scenario equals scenario there).
                a0_check(
                    check,
                    label_scenario.map(|item| item.primary_fossil_indicator_kwh_per_m2_year),
                    on_site_fossil_use,
                )
            }),
        bbl_check: bbl,
        space_heating: heating,
        hot_water,
        hot_water_from_heating,
        standalone_solar,
        lighting: if valid { lighting } else { Vec::new() },
        cooling: cooling.filter(|_| valid),
        pv_systems: if valid {
            input
                .pv_systems
                .iter()
                .map(|system| {
                    let monthly_kwh = monthly_yield_kwh(system, input.total_usable_floor_area_m2);
                    PvSystemYield {
                        id: system.id.clone(),
                        annual_kwh: monthly_kwh.iter().sum(),
                        monthly_kwh,
                    }
                })
                .collect()
        } else {
            Vec::new()
        },
        indicators: indicators.filter(|_| valid),
        external_supply: valid.then_some(external),
        issues,
        warnings,
    }
}

#[derive(Debug, Clone, Copy)]
struct Totals {
    /// EPTot, kWh.
    fossil: f64,
    /// EPrenTot, kWh.
    renewable: f64,
    /// Heat-pump ambient heat, kWh.
    ambient: f64,
    /// Q_H+C;nd for BENG 1, kWh: the §5.4.2 C1 run when every zone has
    /// one, otherwise the need of the supplied ventilation.
    need: f64,
    need_from_fixed_c1: bool,
    /// 5.14a, kWh.
    storage_correction: f64,
    /// §5.5.6.1, kg CO2eq.
    co2_kg: f64,
    /// Annex AB E_P,ZEB;Tot;an, kWh.
    zeb_primary: f64,
    /// Annex AB m_CO2;ZEB, kg CO2eq.
    zeb_co2: f64,
    /// 5.39a–h.
    renewable_by: RenewableByCarrier,
}

/// 5.39a–h: annual renewable primary energy per carrier ri, kWh.
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenewableByCarrier {
    /// 5.39a renelect: PV (and other local renewable electricity).
    pub electricity: f64,
    /// 5.39c renheat from heat pumps (space heating and hot water) and
    /// declared renewable heat.
    pub heat_pump_heat: f64,
    /// 5.39d renheat from solar collectors and PVT.
    pub solar_heat: f64,
    /// 5.39e rencold.
    pub cold: f64,
    /// 5.39f biomass.
    pub biomass: f64,
    /// 5.39g external heat (dh, dw and the collective heat-pump source).
    pub external_heat: f64,
    /// 5.39h external cold.
    pub external_cold: f64,
}

impl RenewableByCarrier {
    pub fn total(&self) -> f64 {
        self.electricity
            + self.heat_pump_heat
            + self.solar_heat
            + self.cold
            + self.biomass
            + self.external_heat
            + self.external_cold
    }

    fn add(&mut self, other: &Self) {
        self.electricity += other.electricity;
        self.heat_pump_heat += other.heat_pump_heat;
        self.solar_heat += other.solar_heat;
        self.cold += other.cold;
        self.biomass += other.biomass;
        self.external_heat += other.external_heat;
        self.external_cold += other.external_cold;
    }
}

/// 5.14a: `f_BAT;cor`. The storage credit is new in 2025+C1 (p. 85–87);
/// NTA 8800:2024 (5.10, p. 84–86) has none.
fn storage_correction_factor(input: &BuildingPerformanceInput) -> f64 {
    if !norm_versions::profile().storage_credit {
        return 0.0;
    }
    match (&input.storage, input.battery_storage_present) {
        (Some(storage), true)
            if storage.building_bound_electrical_kwh + storage.building_bound_thermal_kwh
                >= STORAGE_MIN_CAPACITY_KWH =>
        {
            1.0
        }
        _ => 0.0,
    }
}

#[allow(clippy::too_many_arguments)]
fn compute(
    input: &BuildingPerformanceInput,
    heating: &SpaceHeatingChainAssessment,
    main_heating: &SpaceHeatingChainAssessment,
    cooling: Option<&CoolingAssessment>,
    hot_water: Option<&HotWaterAssessment>,
    standalone_solar: Option<&crate::domestic_hot_water::StandaloneSolarHeating>,
    lighting: &[ZoneLightingResult],
    factors: CarrierFactors,
    carriers: &mut Vec<CarrierMonth>,
    balance: &mut Vec<ElectricityBalanceMonth>,
    services: &mut ServiceEnergyBreakdown,
) -> Totals {
    let bacs = input.bacs_factor;
    let storage_factor = storage_correction_factor(input);
    let mut storage_correction = 0.0;
    let mut co2 = 0.0;
    let mut fossil = 0.0;
    let mut renewable = 0.0;
    let mut renewable_by = RenewableByCarrier::default();
    let mut ambient_total = 0.0;
    let mut zeb_primary = 0.0;
    let mut zeb_co2 = 0.0;
    let zeb_temperature = input
        .zeb_heat_delivery_temperature
        .unwrap_or(ZebHeatTemperature::AtLeast60);
    // AB.71: f_BAT;el;corr = 1 at 5 kWh or more electrical storage.
    let zeb_battery = input.battery_storage_present
        && input
            .storage
            .as_ref()
            .is_some_and(|storage| storage.building_bound_electrical_kwh >= 5.0);
    let zeb_direct_use = zeb_direct_use_fraction(input);
    // 5.31 for electric and gas-driven heat pumps (COP ≥ 1, source < 20 °C).
    let heat_pump_renewable = (heat_pump_generator(input).heat_pump().is_some()
        || heat_pump_generator(input).annex_q().is_some()
        || heat_pump_generator(input).has_gas_heat_pump())
        && input
            .heat_pump_renewable
            .as_ref()
            .is_some_and(|evidence| evidence.source_below_20_c && !evidence.exhaust_air_source);
    // 5.32: only the outdoor-air share of a combined source is renewable.
    let outdoor_share = input
        .heat_pump_renewable
        .as_ref()
        .filter(|evidence| evidence.combined_outdoor_and_exhaust_air)
        .map_or(1.0, |evidence| {
            evidence.outdoor_air_heat_fraction.unwrap_or(0.0)
        });
    // 9.6.8.1.1.2.3: heat taken from a collective heat-pump source, per
    // heating system with its own COP (>= 1).
    let source = factors.heat_pump_source.filter(|_| {
        heating
            .heat_pump_systems
            .iter()
            .any(|system| system.source_heat_booked())
    });
    // NTA 8800:2024 9.6.8.1.1.2.3 (p. 346): source electricity of a 15–20 °C
    // (ground)water or aquifer source, Q_HD;hp;in;bron / EER_bron (23 from
    // 2013, else 16). 2025+C1 replaced it by f_P;el/23 (p. 362–363).
    let source_eer = if input
        .external_supply
        .collective_heat_pump_source
        .as_ref()
        .and_then(|item| item.realised_from_2013)
        == Some(true)
    {
        23.0
    } else {
        16.0
    };
    let source_aux_kwh = |index: usize| -> f64 {
        // 9.6.8.1.1.2.3: 2024 p. 346 and NTA 8800:2023 p. 349.
        if !norm_versions::profile()
            .heat_pump_source_route
            .books_table_sources()
        {
            return 0.0;
        }
        heating
            .heat_pump_systems
            .iter()
            .filter(|system| system.source_15_to_20_c)
            .filter_map(|system| {
                let cop = system.generation_efficiency.filter(|cop| *cop >= 1.0)?;
                let out = system.heat_pump_output_kwh.get(index).copied()?;
                Some(out * (1.0 - 1.0 / cop) / source_eer)
            })
            .sum()
    };
    // Per month: (Q_HD;hp;in;bron, ambient heat of 5.30/5.31 before the
    // outdoor share) over the heating systems.
    let heat_pump_split = |index: usize| -> (f64, f64) {
        let mut collective = 0.0;
        let mut ambient = 0.0;
        for system in &heating.heat_pump_systems {
            let Some(cop) = system.generation_efficiency.filter(|cop| *cop >= 1.0) else {
                continue;
            };
            let out = system
                .heat_pump_output_kwh
                .get(index)
                .copied()
                .unwrap_or(0.0);
            let extracted = out * (1.0 - 1.0 / cop);
            if system.source_heat_booked() {
                collective += extracted;
            } else {
                ambient += extracted;
            }
        }
        (collective, ambient)
    };
    let pv_yields: Vec<[f64; 12]> = input
        .pv_systems
        .iter()
        .map(|system| monthly_yield_kwh(system, input.total_usable_floor_area_m2))
        .collect();
    let hot_water = hot_water.map(|result| &result.months);
    for index in 0..12 {
        let month = (index + 1) as u8;
        let row = &heating.monthly[index];
        let mut by = ServiceMonth::default();
        // 13.184/13.185 (p. 653): the hot-water share of a combi or
        // delivery-set generator is E_W, not E_H. 5.20a (p. 89) weights only
        // E_H by f_BACS, so that share is booked under hot water without it.
        // The generator's auxiliary energy stays with heating (p. 653).
        // 13.184 splits per system: the share comes from the main system
        // (the only one carrying the hot-water load) and applies only to the
        // main system's carriers; additional systems stay E_H × f_BACS.
        let main_row = &main_heating.monthly[index];
        let combi_share = combi_hot_water_share(main_row);
        // E_W part of a carrier, and the carrier as booked (E_H × f_BACS + E_W).
        let hot_water_part = |main: f64| combi_share * main;
        let booked =
            |total: f64, main: f64| bacs * (total - hot_water_part(main)) + hot_water_part(main);
        let heating_part = |total: f64, main: f64| bacs * (total - hot_water_part(main));
        let mut used_el = booked(
            row.generator_electricity_kwh,
            main_row.generator_electricity_kwh,
        ) + bacs * row.auxiliary_electricity_kwh.unwrap_or(0.0);
        let mut used_gas = booked(row.natural_gas_kwh, main_row.natural_gas_kwh);
        let mut used_oil = booked(row.oil_kwh, main_row.oil_kwh);
        by.add(
            F_HEATING,
            C_EL,
            heating_part(
                row.generator_electricity_kwh,
                main_row.generator_electricity_kwh,
            ),
            0.0,
        );
        by.add(
            F_HOT_WATER,
            C_EL,
            hot_water_part(main_row.generator_electricity_kwh),
            0.0,
        );
        by.add(
            F_AUXILIARY,
            C_EL,
            bacs * row.auxiliary_electricity_kwh.unwrap_or(0.0),
            0.0,
        );
        by.add(
            F_HEATING,
            C_GAS,
            heating_part(row.natural_gas_kwh, main_row.natural_gas_kwh),
            F_P_GAS,
        );
        by.add(
            F_HOT_WATER,
            C_GAS,
            hot_water_part(main_row.natural_gas_kwh),
            F_P_GAS,
        );
        by.add(
            F_HEATING,
            C_OIL,
            heating_part(row.oil_kwh, main_row.oil_kwh),
            F_P_OIL,
        );
        by.add(
            F_HOT_WATER,
            C_OIL,
            hot_water_part(main_row.oil_kwh),
            F_P_OIL,
        );
        // Table 5.4: forfait external heat has f_Pren = 0, so it only adds EPTot.
        // 5.20: f_BACS applies to space heating on every carrier.
        // 9.84: E = Q/(η·f_prac) with η_H;gen;equiv;dh = 1.
        let dh_input = row.district_heat_kwh / factors.practice_heat;
        let main_dh_input = main_row.district_heat_kwh / factors.practice_heat;
        let mut used_dh = booked(dh_input, main_dh_input);
        by.add(
            F_HEATING,
            C_DH,
            heating_part(dh_input, main_dh_input),
            factors.district_heat.primary_factor,
        );
        by.add(
            F_HOT_WATER,
            C_DH,
            hot_water_part(main_dh_input),
            factors.district_heat.primary_factor,
        );
        // 5.39g: the renewable share counts Q_H;gen;out of external heat and
        // Q_C;gen;out of absorption chillers on it, without f_BACS.
        let mut renewable_dh_basis = row.district_heat_kwh;
        // 5.39h: Q_C;gen;out of external cold, without f_BACS.
        let mut renewable_dc_basis = 0.0;
        let mut used_dc = 0.0;
        let mut used_dw = 0.0;
        for item in &input.declared_uses {
            let factor = if item.service.bacs_weighted() {
                bacs
            } else {
                1.0
            };
            let value = factor * item.monthly_kwh[index];
            match item.carrier {
                Carrier::El => used_el += value,
                Carrier::Gas => used_gas += value,
                Carrier::Oil => used_oil += value,
            }
            let function = match item.service {
                Service::DomesticHotWater => F_HOT_WATER,
                Service::VentilationFans => F_VENTILATION,
                Service::SpaceCooling => F_COOLING,
                Service::Lighting => F_LIGHTING,
                Service::Humidification => F_HUMIDIFICATION,
                Service::DomesticHotWaterAuxiliary
                | Service::SpaceCoolingAuxiliary
                | Service::PvAuxiliary => F_AUXILIARY,
            };
            let carrier = match item.carrier {
                Carrier::El => C_EL,
                Carrier::Gas => C_GAS,
                Carrier::Oil => C_OIL,
            };
            by.add(function, carrier, value, item.carrier.primary_factor());
        }
        // Chapter 12: steam humidifiers (12.3), carrier electricity, gas or oil.
        used_el += heating.monthly[index].humidification_electricity_kwh;
        used_gas += heating.monthly[index].humidification_fuel_kwh;
        used_oil += heating.monthly[index].humidification_oil_kwh;
        by.add(
            F_HUMIDIFICATION,
            C_EL,
            heating.monthly[index].humidification_electricity_kwh,
            0.0,
        );
        by.add(
            F_HUMIDIFICATION,
            C_GAS,
            heating.monthly[index].humidification_fuel_kwh,
            F_P_GAS,
        );
        by.add(
            F_HUMIDIFICATION,
            C_OIL,
            heating.monthly[index].humidification_oil_kwh,
            F_P_OIL,
        );
        // Chapter 11: fans (11.132), frost protection (11.105) and grille
        // preheating (11.125); not weighted by f_BACS.
        for demand in std::iter::once(&heating.demand).chain(&heating.additional_zone_demands) {
            if let Some(ventilation) = &demand.ventilation {
                let row = &ventilation.months[index];
                let fans = row.fan_electricity_kwh
                    + row.frost_protection_electricity_kwh
                    + row.grille_preheating_electricity_kwh;
                used_el += fans;
                by.add(F_VENTILATION, C_EL, fans, 0.0);
            }
        }
        // Chapter 10 cooling and its auxiliaries, weighted by f_BACS (5.20/5.21).
        let mut ambient_cold = 0.0;
        // CHP electricity of absorption cooling (ε_chp;el) is reported only:
        // 16.11–16.13 credit CHP production of heating and hot-water systems.
        if let Some(assessment) = cooling {
            let month_row = &assessment.months[index];
            used_el += bacs * (month_row.electricity_kwh + month_row.auxiliary_electricity_kwh);
            by.add(F_COOLING, C_EL, bacs * month_row.electricity_kwh, 0.0);
            by.add(
                F_AUXILIARY,
                C_EL,
                bacs * month_row.auxiliary_electricity_kwh,
                0.0,
            );
            // Table 10.30 with 9.65: CHP fuel (natural gas, gross value).
            used_gas += bacs * (month_row.natural_gas_kwh + month_row.chp_heat_kwh);
            by.add(
                F_COOLING,
                C_GAS,
                bacs * (month_row.natural_gas_kwh + month_row.chp_heat_kwh),
                F_P_GAS,
            );
            used_dh += bacs * month_row.district_heat_kwh;
            by.add(
                F_COOLING,
                C_DH,
                bacs * month_row.district_heat_kwh,
                factors.district_heat.primary_factor,
            );
            renewable_dh_basis += month_row.district_heat_cold_kwh;
            by.renewable[F_COOLING] +=
                month_row.district_heat_cold_kwh * factors.district_heat.renewable_factor;
            // 10.78: f_prpr of external cold.
            used_dc += bacs * month_row.district_cold_kwh / factors.practice_cold;
            by.add(
                F_COOLING,
                C_DC,
                bacs * month_row.district_cold_kwh / factors.practice_cold,
                factors.district_cold.primary_factor,
            );
            by.renewable[F_COOLING] += month_row.district_cold_kwh
                * factors.district_cold.renewable_factor
                + month_row.ambient_cold_kwh * F_PREN_RENCOLD;
            renewable_dc_basis += month_row.district_cold_kwh;
            ambient_cold = month_row.ambient_cold_kwh;
        }
        // Chapter 14 lighting (electricity, months by t_mi/t_an).
        let lighting_el = lighting
            .iter()
            .map(|zone| zone.monthly_kwh[index])
            .sum::<f64>();
        used_el += lighting_el;
        by.add(F_LIGHTING, C_EL, lighting_el, 0.0);
        let mut hot_water_ambient = 0.0;
        let mut hot_water_chp = 0.0;
        // 5.39d: solar heat for hot water and the space-heating node.
        let mut solar_heat = row.solar_gain_kwh;
        // 13.67: pump energy of standalone space-heating solar systems.
        if let Some(solar) = standalone_solar {
            let pumps = solar.auxiliary_kwh.get(index).copied().unwrap_or(0.0);
            used_el += pumps;
            by.add(F_AUXILIARY, C_EL, pumps, 0.0);
        }
        // §13.8.4.6: table 13.22 biomass appliances (bmB).
        let mut hot_water_biomass = 0.0;
        let mut hot_water_biomass_heat = 0.0;
        if let Some(months) = &hot_water {
            let row = &months[index];
            // 13.1/13.3 per generator carrier; table 5.2 or annex P for
            // external heat (dw).
            used_el += row.electricity_kwh;
            used_gas += row.natural_gas_kwh;
            used_oil += row.oil_kwh;
            by.add(F_HOT_WATER, C_EL, row.electricity_kwh, 0.0);
            by.add(F_HOT_WATER, C_GAS, row.natural_gas_kwh, F_P_GAS);
            by.add(F_HOT_WATER, C_OIL, row.oil_kwh, F_P_OIL);
            // 13.152: f_prac;gi of external heat for hot water.
            used_dw += row.district_heat_kwh / factors.practice_hot_water;
            by.add(
                F_HOT_WATER,
                C_DW,
                row.district_heat_kwh / factors.practice_hot_water,
                factors.district_hot_water.primary_factor,
            );
            used_el += row.auxiliary_electricity_kwh;
            by.add(F_AUXILIARY, C_EL, row.auxiliary_electricity_kwh, 0.0);
            hot_water_ambient = row.ambient_heat_kwh;
            hot_water_chp = row.chp_electricity_kwh;
            solar_heat += row.solar_renewable_kwh;
            hot_water_biomass = row.biomass_kwh;
            hot_water_biomass_heat = row.biomass_output_kwh;
        }
        let source_aux = source_aux_kwh(index);
        if source_aux > 0.0 {
            used_el += source_aux;
            by.add(F_AUXILIARY, C_EL, source_aux, 0.0);
        }
        // 5.24/5.25 with E_nEPus;el = 0 (5.27): self-use capped at EP use.
        let produced_renewable: f64 = input
            .on_site_production
            .iter()
            .map(|item| item.monthly_kwh[index])
            .sum::<f64>()
            + pv_yields.iter().map(|yields| yields[index]).sum::<f64>();
        // 16.11–16.13/16.16: heating and hot-water CHP electricity is own
        // production, not renewable and outside 5.14a (5.14b).
        // 16.12/5.24 carry no f_BACS (a penalty on use only, 5.5.8).
        let chp_electricity = row.chp_electricity_kwh + hot_water_chp;
        let produced = produced_renewable + chp_electricity;
        let self_used = produced.min(used_el);
        // 5.26 summed over producers.
        let exported = produced - self_used;
        // 5.16: delivered electricity is use minus self-used production.
        let delivered_el = used_el - self_used;
        for (carrier, used, delivered) in [
            (Carrier::El, used_el, delivered_el),
            (Carrier::Gas, used_gas, used_gas),
            (Carrier::Oil, used_oil, used_oil),
        ] {
            fossil += delivered * carrier.primary_factor();
            co2 += delivered * carrier.co2_factor();
            carriers.push(CarrierMonth {
                carrier: carrier.code(),
                month,
                used_kwh: used,
                delivered_kwh: delivered,
            });
        }
        // Tables 5.2/5.3 or annex P (§5.8) for external heat and hot water.
        let dh = factors.district_heat;
        let dw = factors.district_hot_water;
        fossil += used_dh * dh.primary_factor + used_dw * dw.primary_factor;
        co2 += used_dh * dh.co2_kg_per_kwh + used_dw * dw.co2_kg_per_kwh;
        // 5.20 and 9.6.8.1.1.2.3: Q_HD;hp;in;bron at the source factors,
        // not weighted by f_BACS.
        let (collective_extracted, individual_extracted) = heat_pump_split(index);
        let source_heat = if source.is_some() {
            collective_extracted
        } else {
            0.0
        };
        if let Some(source) = source {
            fossil += source_heat * source.primary_factor;
            co2 += source_heat * source.co2_kg_per_kwh;
        }
        if let Some(source) = source {
            by.add(F_SOURCE, C_DH, source_heat, source.primary_factor);
            by.renewable[F_SOURCE] += source_heat * source.renewable_factor;
        }
        // 5.20 books Q_HD;hp;in;bron as carrier dh (its own factors above).
        let reported_dh = used_dh + if source.is_some() { source_heat } else { 0.0 };
        // Tables 5.2/5.3: bmA f_P 0,0, bmB 0,5, bmC 1,0 (× 0,104 for CO2).
        let used_bm_b = booked(row.biomass_kwh, main_row.biomass_kwh) + hot_water_biomass;
        let used_bm_a = booked(row.biomass_class_a_kwh, main_row.biomass_class_a_kwh);
        let used_bm_c = booked(row.biomass_class_c_kwh, main_row.biomass_class_c_kwh);
        let used_bm = used_bm_a + used_bm_b + used_bm_c;
        for (kwh, main, primary) in [
            (row.biomass_kwh, main_row.biomass_kwh, F_P_BIOMASS_B),
            (row.biomass_class_a_kwh, main_row.biomass_class_a_kwh, 0.0),
            (row.biomass_class_c_kwh, main_row.biomass_class_c_kwh, 1.0),
        ] {
            by.add(F_HEATING, C_BM, heating_part(kwh, main), primary);
            by.add(F_HOT_WATER, C_BM, hot_water_part(main), primary);
        }
        by.add(F_HOT_WATER, C_BM, hot_water_biomass, F_P_BIOMASS_B);
        fossil += used_bm_b * F_P_BIOMASS_B + used_bm_c;
        let k_biomass = norm_versions::profile().k_co2_biomass;
        co2 += used_bm_b * 0.5 * k_biomass + used_bm_c * k_biomass;
        if used_bm > 0.0 {
            carriers.push(CarrierMonth {
                carrier: "bm",
                month,
                used_kwh: used_bm,
                delivered_kwh: used_bm,
            });
        }
        if reported_dh > 0.0 {
            carriers.push(CarrierMonth {
                carrier: "dh",
                month,
                used_kwh: reported_dh,
                delivered_kwh: reported_dh,
            });
        }
        if used_dw > 0.0 {
            carriers.push(CarrierMonth {
                carrier: "dw",
                month,
                used_kwh: used_dw,
                delivered_kwh: used_dw,
            });
        }
        // Tables 5.2–5.4 or annex P: external cold.
        let dc = factors.district_cold;
        fossil += used_dc * dc.primary_factor;
        co2 += used_dc * dc.co2_kg_per_kwh;
        if used_dc > 0.0 {
            carriers.push(CarrierMonth {
                carrier: "dc",
                month,
                used_kwh: used_dc,
                delivered_kwh: used_dc,
            });
        }
        // Annex AB (informative): ZEB indicator next to chapter 5.
        let (zeb_p, zeb_c) = zeb_month(
            zeb_direct_use[index],
            zeb_battery,
            used_el,
            produced_renewable,
            chp_electricity,
            used_gas,
            used_oil,
            used_bm,
            used_dh + used_dw,
            zeb_temperature,
            used_dc,
            source_heat,
        );
        zeb_primary += zeb_p;
        zeb_co2 += zeb_c;
        // 5.10 and 5.13: exported electricity is subtracted at f_P;exp;el.
        fossil -= exported * F_P_ELECTRICITY;
        co2 -= exported * Carrier::El.co2_factor();
        // 5.14a/5.14b: renewable production only (CHP excluded); the
        // correction is left out of the CO2 emission (§5.5.6.1).
        let correction =
            produced_renewable.min(used_el) * STORAGE_CORRECTION_FACTOR * storage_factor;
        fossil -= correction;
        storage_correction += correction;
        balance.push(ElectricityBalanceMonth {
            month,
            used_kwh: used_el,
            produced_kwh: produced,
            produced_renewable_kwh: produced_renewable,
            self_used_kwh: self_used,
            exported_kwh: exported,
        });

        // 5.30/5.31: ambient heat of the space-heating heat pump.
        // A collective source counts through f_Pren;dh;hp;in;bron instead.
        // A collective source counts through Q_HD;hp;in;bron instead.
        let ambient = if heat_pump_renewable {
            individual_extracted * outdoor_share
        } else {
            0.0
        };
        ambient_total += ambient;
        let declared_heat: f64 = input
            .declared_renewable_heat
            .iter()
            .map(|item| item.monthly_kwh[index])
            .sum();
        // 5.29 and 5.39.
        // 5.30: biomass counts its delivered heat with f_Pren;bmB.
        // 5.39f with table 5.4: f_Pren bmA 1,0, bmB 0,5, bmC 0 on the
        // delivered heat, split by fuel when classes are mixed.
        let biomass_fuel = row.biomass_kwh + row.biomass_class_a_kwh + row.biomass_class_c_kwh;
        let heating_biomass_heat = if biomass_fuel > 0.0 {
            // Only the heat of the biomass appliances (a `multiple` set
            // also holds other generators).
            row.biomass_output_kwh * (row.biomass_class_a_kwh / F_PREN_BIOMASS_B + row.biomass_kwh)
                / biomass_fuel
        } else {
            0.0
        };
        let biomass_heat = heating_biomass_heat + hot_water_biomass_heat;
        // 5.39 per energy function; renewable electricity stays a
        // building-level term.
        by.renewable[F_HEATING] += ambient * F_PREN_RENHEAT
            + row.solar_gain_kwh * F_PREN_RENHEAT
            + heating_biomass_heat * F_PREN_BIOMASS_B
            + row.district_heat_kwh * dh.renewable_factor;
        by.renewable[F_HOT_WATER] += (declared_heat + hot_water_ambient) * F_PREN_RENHEAT
            + (solar_heat - row.solar_gain_kwh) * F_PREN_RENHEAT
            + hot_water_biomass_heat * F_PREN_BIOMASS_B
            + used_dw * dw.renewable_factor;
        // 5.39: external supply at f_Pren;dX and the collective source.
        // 5.39a–h per carrier ri; their sum is EPrenTot (5.28).
        let month_renewable = RenewableByCarrier {
            electricity: produced_renewable * F_PREN_RENELECT,
            heat_pump_heat: (ambient + declared_heat + hot_water_ambient) * F_PREN_RENHEAT,
            solar_heat: solar_heat * F_PREN_RENHEAT,
            cold: ambient_cold * F_PREN_RENCOLD,
            biomass: biomass_heat * F_PREN_BIOMASS_B,
            external_heat: renewable_dh_basis * dh.renewable_factor
                + used_dw * dw.renewable_factor
                + source.map_or(0.0, |item| source_heat * item.renewable_factor),
            external_cold: renewable_dc_basis * dc.renewable_factor,
        };
        renewable += month_renewable.total();
        renewable_by.add(&month_renewable);
        // §5.5.3 breakdown: self-used production shared by electricity use.
        let delivered_share = if used_el > 0.0 {
            delivered_el / used_el
        } else {
            1.0
        };
        for (function, service) in ENERGY_FUNCTIONS.iter().enumerate() {
            for (carrier, code) in BREAKDOWN_CARRIERS.iter().enumerate() {
                let used = by.used[function][carrier];
                if used.abs() <= 0.0 {
                    continue;
                }
                let (delivered, primary) = if carrier == C_EL {
                    let delivered = used * delivered_share;
                    (delivered, delivered * F_P_ELECTRICITY)
                } else {
                    (used, by.fossil[function][carrier])
                };
                services.months.push(ServiceEnergyMonth {
                    service,
                    carrier: code,
                    month,
                    used_kwh: used,
                    delivered_kwh: delivered,
                    primary_fossil_kwh: primary,
                });
            }
            if by.renewable[function] != 0.0 {
                services.renewable.push(ServiceRenewableMonth {
                    service,
                    month,
                    renewable_primary_kwh: by.renewable[function],
                });
            }
        }
        services.adjustments.push(BuildingEnergyAdjustmentMonth {
            month,
            exported_electricity_credit_kwh: exported * F_P_ELECTRICITY,
            storage_correction_kwh: correction,
            renewable_electricity_kwh: month_renewable.electricity,
        });
    }
    services.finish_annual();
    let zone_demands = || std::iter::once(&heating.demand).chain(&heating.additional_zone_demands);
    // §5.4.2: the fixed C1 run, when chapter 11 supplied it for every zone.
    let fixed_c1_need: Option<f64> = zone_demands()
        .map(|demand| {
            demand
                .fixed_c1
                .as_ref()
                .filter(|run| run.status == "calculated_unverified")
                .map(|run| {
                    run.annual_heating_need_kwh.unwrap_or(0.0)
                        + run.annual_cooling_need_kwh.unwrap_or(0.0)
                })
        })
        .sum();
    let need = fixed_c1_need.unwrap_or_else(|| {
        zone_demands()
            // §5.4.2: without the recoverable system losses.
            .map(|demand| {
                demand
                    .annual_heating_need_without_recoverable_kwh
                    .unwrap_or(0.0)
                    + demand
                        .annual_cooling_need_without_recoverable_kwh
                        .unwrap_or(0.0)
            })
            .sum()
    });
    Totals {
        fossil,
        renewable,
        ambient: ambient_total,
        need,
        need_from_fixed_c1: fixed_c1_need.is_some(),
        storage_correction,
        co2_kg: co2,
        zeb_primary,
        zeb_co2,
        renewable_by,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annex_p::{AnnexPRoute, CollectiveHeatPumpSource};
    use crate::space_heating_chain::HeatPumpGenerator;
    use serde_json::json;

    /// §5.5.3: the per-function rows add up to the carriers, EPTot and
    /// EPrenTot.
    fn assert_services_reconcile(result: &BuildingPerformanceAssessment) {
        let services = &result.energy_by_service;
        for row in &result.carriers {
            let (used, delivered) = services
                .months
                .iter()
                .filter(|item| item.carrier == row.carrier && item.month == row.month)
                .fold((0.0, 0.0), |(u, d), item| {
                    (u + item.used_kwh, d + item.delivered_kwh)
                });
            assert!((used - row.used_kwh).abs() < 1e-6, "{}", row.carrier);
            assert!(
                (delivered - row.delivered_kwh).abs() < 1e-6,
                "{}",
                row.carrier
            );
        }
        let fossil: f64 = services
            .months
            .iter()
            .map(|item| item.primary_fossil_kwh)
            .sum::<f64>()
            - services
                .adjustments
                .iter()
                .map(|item| item.exported_electricity_credit_kwh + item.storage_correction_kwh)
                .sum::<f64>();
        let expected = result.annual_primary_fossil_kwh.unwrap();
        assert!((fossil - expected).abs() < 1e-6, "{fossil} vs {expected}");
        let renewable: f64 = services
            .renewable
            .iter()
            .map(|item| item.renewable_primary_kwh)
            .sum::<f64>()
            + services
                .adjustments
                .iter()
                .map(|item| item.renewable_electricity_kwh)
                .sum::<f64>();
        let expected = result.annual_renewable_primary_kwh.unwrap();
        assert!(
            (renewable - expected).abs() < 1e-6,
            "{renewable} vs {expected}"
        );
    }

    /// §7.5.3.1/7.5.3.2: a declared flux is checked against tables 7.2/7.3
    /// (office 5·0,30 + 4 = 5,5 W/m², with q_L 1,25 W/m² 6,75 W/m²).
    #[test]
    fn declared_internal_gains_are_checked_against_tables_7_2_and_7_3() {
        use crate::monthly_demand::{InternalGains, UsageFunction};
        let codes = |flux: f64, function: UsageFunction| {
            let mut sample = input();
            sample.space_heating.demand.usage_function = function;
            sample.space_heating.demand.function_areas.clear();
            sample.space_heating.demand.usage_fit = None;
            sample.space_heating.demand.internal_gains = InternalGains::Declared {
                heat_flux_w_per_m2: flux,
                source_reference: "test".into(),
            };
            declared_gain_warnings(&sample)
                .into_iter()
                .map(|item| item.code)
                .collect::<Vec<_>>()
        };
        assert!(codes(5.5, UsageFunction::Office).is_empty());
        assert!(codes(6.75, UsageFunction::Office).is_empty());
        assert_eq!(
            codes(3.0, UsageFunction::Office),
            ["internal_gains_declared_below_table"]
        );
        assert_eq!(
            codes(9.0, UsageFunction::Office),
            ["internal_gains_declared_differs_from_table"]
        );
        assert_eq!(
            codes(5.0, UsageFunction::Residential),
            ["internal_gains_declared_residential"]
        );
        // The residential 7.21 gain is not a declared flux.
        assert!(declared_gain_warnings(&input()).is_empty());
        // A zone whose function areas are all residential, with an index path.
        let mut sample = input();
        sample.space_heating.demand.usage_fit = None;
        sample.space_heating.demand.function_areas = vec![
            crate::monthly_demand::UsageFunctionArea {
                function: UsageFunction::Residential,
                area_m2: 60.0,
            },
            crate::monthly_demand::UsageFunctionArea {
                function: UsageFunction::Residential,
                area_m2: 40.0,
            },
        ];
        sample.space_heating.demand.internal_gains = InternalGains::Declared {
            heat_flux_w_per_m2: 5.0,
            source_reference: "test".into(),
        };
        let warnings = declared_gain_warnings(&sample);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, "internal_gains_declared_residential");
        assert_eq!(
            warnings[0].path,
            "spaceHeating.demand.internalGains.heatFluxWPerM2"
        );
    }

    fn chain() -> SpaceHeatingChainInput {
        serde_json::from_str(include_str!(
            "../../../training-data/nta8800-space-heating-chain-synthetic.json"
        ))
        .unwrap()
    }

    /// Hydronic system whose pump is outside the plot (test fixture only).
    fn none_on_site_system() -> crate::space_heating_chain::DistributionSystem {
        serde_json::from_value(json!({
            "installation": "individual",
            "usageFunction": "residential",
            "connectedStoreys": 1,
            "pipeTransmittance": {"method": "forfait", "insulation": {"state": "unknown"}},
            "valvesInsulated": false,
            "pump": {"method": "none_on_site", "sourceReference": "pump in the supplier's station"},
            "sourceReference": "synthetic"
        }))
        .unwrap()
    }

    fn input() -> BuildingPerformanceInput {
        serde_json::from_value(json!({
            "calculationScope": "residential",
            "totalUsableFloorAreaM2": 100.0,
            "areaSourceReference": "synthetic plan",
            "spaceHeating": chain(),
            "bacsFactor": 1.0,
            "bacsSourceReference": "residential, no BACS",
            "useInventoryComplete": true,
            "declaredUses": [
                {"id": "dhw", "service": "domestic_hot_water", "carrier": "gas",
                 "monthlyKwh": vec![150.0; 12], "sourceReference": "synthetic chapter 13"},
                {"id": "fans", "service": "ventilation_fans", "carrier": "el",
                 "monthlyKwh": vec![20.0; 12], "sourceReference": "synthetic chapter 11"}
            ],
            "productionInventoryComplete": true,
            "onSiteProduction": [
                {"id": "pv", "kind": "pv",
                 "monthlyKwh": [20.0, 40.0, 80.0, 110.0, 140.0, 140.0, 140.0, 120.0, 90.0, 60.0, 25.0, 15.0],
                 "sourceReference": "synthetic chapter 16"}
            ],
            "demandUsesFixedC1Ventilation": false,
            "batteryStoragePresent": false
        }))
        .unwrap()
    }

    #[test]
    fn primary_energy_follows_5_10_with_pv_self_use_and_export() {
        let sample = input();
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let heating = &result.space_heating;
        let mut expected = 0.0;
        let pv: [f64; 12] = [
            20.0, 40.0, 80.0, 110.0, 140.0, 140.0, 140.0, 120.0, 90.0, 60.0, 25.0, 15.0,
        ];
        for (index, row) in heating.monthly.iter().enumerate() {
            let el = row.auxiliary_electricity_kwh.unwrap() + 20.0;
            let gas = row.natural_gas_kwh + 150.0;
            let self_used = pv[index].min(el);
            let exported = pv[index] - self_used;
            expected += (el - self_used) * 1.45 + gas * 1.0 - exported * 1.45;
            let month = &result.electricity_balance[index];
            assert!((month.self_used_kwh - self_used).abs() < 1e-9);
            assert!((month.exported_kwh - exported).abs() < 1e-9);
        }
        let fossil = result.annual_primary_fossil_kwh.unwrap();
        assert!((fossil - expected).abs() < 1e-6);
        // Equal electricity factors make the net result month-independent.
        let el_total: f64 = heating
            .monthly
            .iter()
            .map(|row| row.auxiliary_electricity_kwh.unwrap() + 20.0)
            .sum();
        let gas_total = heating.annual_natural_gas_kwh.unwrap() + 1800.0;
        let pv_total: f64 = pv.iter().sum();
        assert!((fossil - ((el_total - pv_total) * 1.45 + gas_total)).abs() < 1e-6);
        let renewable = result.annual_renewable_primary_kwh.unwrap();
        assert!((renewable - pv_total * 1.45).abs() < 1e-9);
        // BENG 2 rounded up to 0,01 and BENG 3 down to 0,1.
        let beng2 = result.primary_fossil_indicator_kwh_per_m2_year.unwrap();
        assert!(beng2 >= fossil / 100.0 && beng2 - fossil / 100.0 < 0.01);
        let share = 100.0 * renewable / (fossil + renewable);
        let beng3 = result.renewable_share_percent.unwrap();
        assert!(beng3 <= share && share - beng3 < 0.1);
        // Annex IX on the rounded BENG 2.
        let expected_class = indicative_label_class(LabelFunction::Residential, beng2).unwrap();
        assert_eq!(result.indicative_label_class, Some(expected_class));
        // Without confirmed C1 ventilation no need indicator is reported.
        assert!(result.need_indicator_kwh_per_m2_year.is_none());
        assert!(!result.label_available);
    }

    #[test]
    fn need_indicator_only_with_confirmed_c1() {
        let mut sample = input();
        sample.demand_uses_fixed_c1_ventilation = true;
        let result = assess_building_performance(&sample);
        let need = result.annual_heating_and_cooling_need_kwh.unwrap();
        let beng1 = result.need_indicator_kwh_per_m2_year.unwrap();
        assert!(beng1 >= need / 100.0 && beng1 - need / 100.0 < 0.01);
    }

    #[test]
    fn chapter_11_ventilation_gives_beng1_and_fan_energy() {
        let mut sample = input();
        let without = assess_building_performance(&sample);
        let demand = &mut sample.space_heating.demand;
        demand.ventilation_flows.clear();
        demand.ventilation = Some(
            serde_json::from_value(serde_json::json!({
                "zoneId": demand.zone_id,
                "usableFloorAreaM2": demand.usable_floor_area_m2,
                "category": "residential",
                "functions": [{"function": "residential", "areaM2": demand.usable_floor_area_m2}],
                "dwellingCount": 1,
                "buildingHeightM": 9.0,
                "constructionYear": 2020,
                "heatingSetpointC": demand.setpoints.heating_c,
                "coolingSetpointC": demand.setpoints.cooling_c,
                "system": {"kind": "single", "unit": {"variant": "c4a", "ducts": "luka_a_b_c", "equipmentReference": "synthetic"}},
                "infiltration": {"method": "measured", "qv10DmPerSM2": 0.4, "sourceReference": "synthetic"},
                "fans": {"method": "forfait", "current": "dc", "manufactureYear": 2020},
                "sourceReference": "synthetic"
            }))
            .unwrap(),
        );
        sample
            .declared_uses
            .retain(|item| item.service != Service::VentilationFans);
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        assert!(!sample.demand_uses_fixed_c1_ventilation);
        let beng1 = result.need_indicator_kwh_per_m2_year.unwrap();
        let fixed = result.space_heating.demand.fixed_c1.as_ref().unwrap();
        let need = fixed.annual_heating_need_kwh.unwrap() + fixed.annual_cooling_need_kwh.unwrap();
        assert!((result.annual_heating_and_cooling_need_kwh.unwrap() - need).abs() < 1e-9);
        assert!(beng1 > 0.0);
        let fans = result
            .space_heating
            .demand
            .ventilation
            .as_ref()
            .unwrap()
            .annual_fan_electricity_kwh;
        assert!(fans > 0.0);
        assert!(without.need_indicator_kwh_per_m2_year.is_none());
        // Declared fan energy next to chapter 11 counts twice.
        sample.declared_uses.push(DeclaredUse {
            id: "fans".into(),
            service: Service::VentilationFans,
            carrier: Carrier::El,
            monthly_kwh: vec![10.0; 12],
            source_reference: "x".into(),
        });
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "ventilation_fans_double_count"));
    }

    fn external_heat_sample(declared: bool) -> BuildingPerformanceInput {
        use crate::space_heating_chain::ExternalHeatGenerator;
        let mut sample = input();
        sample.space_heating.generator = Generator::ExternalHeat(ExternalHeatGenerator {
            supplier_reference: "contract".into(),
            quality_declaration_present: declared,
            auxiliary: Some(crate::space_heating_chain::OtherGeneratorAuxiliary {
                electrically_connected_devices: 1,
                nominal_power_kw: None,
                source_reference: "delivery set".into(),
            }),
        });
        sample.space_heating.distribution_system = Some(none_on_site_system());
        sample
    }

    #[test]
    fn annex_p_fixture_resolves_all_carriers() {
        let supply: ExternalSupply = serde_json::from_str(include_str!(
            "../../../training-data/nta8800-annex-p-synthetic.json"
        ))
        .unwrap();
        let mut sample = input();
        sample.external_supply = supply;
        let mut issues = Vec::new();
        let result = resolve_external(&sample, &mut issues);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(result.quality_declaration_used);
        let heat = result.declared.district_heat;
        assert!(heat.primary_factor > 0.0 && heat.primary_factor < 0.9);
        assert!(heat.renewable_factor > 0.5);
        assert_eq!(result.declared.district_hot_water.primary_factor, 0.55);
        // EER 20 ≥ 8: fully renewable generator (5.49).
        let cold = result.cooling.as_ref().unwrap();
        assert_eq!(cold.generators[0].renewable_factor, 1.0);
        assert_eq!(result.forfait.district_heat, crate::annex_p::HEAT_FORFAIT);
        assert_eq!(result.forfait.district_cold, crate::annex_p::COLD_FORFAIT);
    }

    #[test]
    fn function_lists_follow_section_5_3_1() {
        use crate::bbl_requirements::{BblFunction, BblFunctionArea};
        let codes = |sample: &BuildingPerformanceInput| -> Vec<&'static str> {
            assess_building_performance(sample)
                .issues
                .iter()
                .map(|item| item.code)
                .collect()
        };
        let warning_codes = |sample: &BuildingPerformanceInput| -> Vec<&'static str> {
            assess_building_performance(sample)
                .warnings
                .iter()
                .map(|item| item.code)
                .collect()
        };
        let mut sample = input();
        // p. 70: a dwelling part and an office part are never weighted.
        sample.bbl_functions = vec![
            BblFunctionArea {
                function: BblFunction::OtherResidential,
                area_m2: 60.0,
            },
            BblFunctionArea {
                function: BblFunction::Office,
                area_m2: 40.0,
            },
        ];
        assert!(codes(&sample).contains(&"bbl_functions_residential_utility_mixed"));
        // A utility row on a residential calculation.
        sample.bbl_functions = vec![BblFunctionArea {
            function: BblFunction::Office,
            area_m2: 100.0,
        }];
        assert!(codes(&sample).contains(&"bbl_functions_scope_mismatch"));
        // p. 136: a holiday home ('andere logiesfunctie') is woningbouw, so
        // it fits a residential calculation.
        sample.bbl_functions = vec![BblFunctionArea {
            function: BblFunction::OtherLodging,
            area_m2: 100.0,
        }];
        assert!(!codes(&sample)
            .iter()
            .any(|code| code.starts_with("bbl_function")));
        // Areas that do not describe A_g;tot are reported, not refused.
        sample.bbl_functions = vec![BblFunctionArea {
            function: BblFunction::OtherResidential,
            area_m2: 80.0,
        }];
        assert!(!codes(&sample).contains(&"bbl_function_areas_sum_mismatch"));
        assert!(warning_codes(&sample).contains(&"bbl_function_areas_sum_mismatch"));
        sample.bbl_functions[0].area_m2 = 100.0;
        assert!(!codes(&sample)
            .iter()
            .any(|code| code.starts_with("bbl_function")));
        assert!(!warning_codes(&sample).contains(&"bbl_function_areas_sum_mismatch"));
        // Label functions are checked on a residential calculation too.
        sample.label_functions = vec![LabelFunctionArea {
            function: LabelFunction::Residential,
            area_m2: 70.0,
        }];
        assert!(warning_codes(&sample).contains(&"label_function_areas_sum_mismatch"));
        sample.label_functions.clear();
        // Utility label functions: no woonfunctie, areas sum to A_g;tot.
        let mut utility = input();
        utility.calculation_scope = CalculationScope::Utility;
        utility.label_functions = vec![
            LabelFunctionArea {
                function: LabelFunction::Office,
                area_m2: 50.0,
            },
            LabelFunctionArea {
                function: LabelFunction::Residential,
                area_m2: 50.0,
            },
        ];
        assert!(codes(&utility).contains(&"label_functions_residential_in_utility"));
        utility.label_functions = vec![LabelFunctionArea {
            function: LabelFunction::Office,
            area_m2: 87.5,
        }];
        assert!(!codes(&utility).contains(&"label_function_areas_sum_mismatch"));
        assert!(warning_codes(&utility).contains(&"label_function_areas_sum_mismatch"));
        utility.label_functions[0].area_m2 = 99.6;
        assert!(!codes(&utility)
            .iter()
            .any(|code| code.starts_with("label_function")));
        assert!(!warning_codes(&utility).contains(&"label_function_areas_sum_mismatch"));
    }

    #[test]
    fn invalid_function_areas_withhold_chapter_five_outputs() {
        let mut sample = input();
        sample.bbl_functions = vec![BblFunctionArea {
            function: BblFunction::OtherResidential,
            area_m2: 0.0,
        }];
        let result = assess_building_performance(&sample);
        assert!(result.issues.iter().any(|item| {
            item.code == "bbl_function_areas_invalid" && item.path == "bblFunctions"
        }));
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(!result
            .warnings
            .iter()
            .any(|item| item.code == "bbl_function_areas_sum_mismatch"));

        sample.bbl_functions = vec![
            BblFunctionArea {
                function: BblFunction::OtherResidential,
                area_m2: f64::MAX,
            },
            BblFunctionArea {
                function: BblFunction::OtherResidential,
                area_m2: f64::MAX,
            },
        ];
        let result = assess_building_performance(&sample);
        assert!(result.issues.iter().any(|item| {
            item.code == "bbl_function_areas_invalid" && item.path == "bblFunctions"
        }));
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(!result
            .warnings
            .iter()
            .any(|item| item.code == "bbl_function_areas_sum_mismatch"));

        sample.bbl_functions.clear();
        sample.label_functions = vec![LabelFunctionArea {
            function: LabelFunction::Residential,
            area_m2: 0.0,
        }];
        let result = assess_building_performance(&sample);
        assert!(result.issues.iter().any(|item| {
            item.code == "label_function_areas_invalid" && item.path == "labelFunctions"
        }));
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(!result
            .warnings
            .iter()
            .any(|item| item.code == "label_function_areas_sum_mismatch"));

        sample.label_functions = vec![
            LabelFunctionArea {
                function: LabelFunction::Residential,
                area_m2: f64::MAX,
            },
            LabelFunctionArea {
                function: LabelFunction::Residential,
                area_m2: f64::MAX,
            },
        ];
        let result = assess_building_performance(&sample);
        assert!(result.issues.iter().any(|item| {
            item.code == "label_function_areas_invalid" && item.path == "labelFunctions"
        }));
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(!result
            .warnings
            .iter()
            .any(|item| item.code == "label_function_areas_sum_mismatch"));
    }

    #[test]
    fn residential_label_function_list_refuses_utility_function() {
        let mut sample = input();
        sample.label_functions = vec![LabelFunctionArea {
            function: LabelFunction::Office,
            area_m2: sample.total_usable_floor_area_m2,
        }];
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(result.indicative_label_class.is_none());
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "label_function_scope_mismatch"
                && item.path == "labelFunctions"));
    }

    #[test]
    fn utility_single_label_function_reports_only_its_own_path() {
        let mut sample = input();
        sample.calculation_scope = CalculationScope::Utility;
        sample.label_function = Some(LabelFunction::Residential);
        sample.label_functions.clear();

        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(result.issues.iter().any(|item| {
            item.code == "label_function_scope_mismatch" && item.path == "labelFunction"
        }));
        assert!(!result
            .issues
            .iter()
            .any(|item| item.code == "label_functions_residential_in_utility"));
    }

    #[test]
    fn lighting_burning_hours_factor_withholds_the_label() {
        let mut sample = input();
        assert!(!usage_fit_applied(&sample));
        sample.lighting = vec![serde_json::from_value(json!({
            "zoneId": "zone", "functions": [], "lightingZones": [],
            "sourceReference": "x", "burningHoursFactor": 1.2
        }))
        .unwrap()];
        // Annex Z (p. 1133): table 14.1 is a fixed policy factor.
        assert!(usage_fit_applied(&sample));
    }

    #[test]
    fn standard_insulation_needs_the_construction_year() {
        let mut sample = input();
        sample.construction_year = None;
        let result = assess_building_performance(&sample);
        assert_eq!(dwelling_count(&sample), Some(1));
        assert!(result
            .warnings
            .iter()
            .any(|item| item.code == "standard_insulation_construction_year_missing"));
        // An older edition reports no chapter 5 block, so no standard to
        // miss the year for (2022 has no standard at all, p. 72–73).
        for version in [NormVersion::V2024, NormVersion::V2023, NormVersion::V2022] {
            sample.norm_version = version;
            let result = assess_building_performance(&sample);
            assert!(result.chapter5.is_none());
            assert!(!result
                .warnings
                .iter()
                .any(|item| item.code == "standard_insulation_construction_year_missing"));
        }
        sample.norm_version = NormVersion::V2025C1;
        sample.construction_year = Some(1975);
        let result = assess_building_performance(&sample);
        assert!(!result
            .warnings
            .iter()
            .any(|item| item.code == "standard_insulation_construction_year_missing"));
    }

    #[test]
    fn dwelling_label_uses_emg_forfait_and_utility_the_declaration() {
        let mut sample = external_heat_sample(true);
        sample.external_supply.heating = Some(AnnexPRoute::Declared {
            primary_factor: 0.42,
            renewable_factor: 0.35,
            co2_kg_per_kwh: 0.05,
            declaration_reference: "BCRG EMG-verklaring".into(),
            measured_only: true,
        });
        sample.calculation_scope = CalculationScope::Residential;
        let dwelling = assess_building_performance(&sample);
        assert_eq!(
            dwelling.status, "calculated_unverified",
            "{:?}",
            dwelling.issues
        );
        let scenarios = &dwelling.indicators.as_ref().unwrap().scenarios;
        let declared = &scenarios[0];
        let forfait = scenarios
            .iter()
            .find(|item| item.kind == ScenarioKind::EmgForfait)
            .unwrap();
        assert!(
            forfait.primary_fossil_indicator_kwh_per_m2_year
                > declared.primary_fossil_indicator_kwh_per_m2_year
        );
        // Omgevingsregeling art. 5.11 lid 4: the label uses EMGforf ...
        assert_eq!(
            dwelling.label_primary_fossil_indicator_kwh_per_m2_year,
            Some(forfait.primary_fossil_indicator_kwh_per_m2_year)
        );
        assert_eq!(
            dwelling.indicative_label_class,
            indicative_label_class(
                LabelFunction::Residential,
                forfait.primary_fossil_indicator_kwh_per_m2_year
            )
        );
        // ... while BENG 2 stays on the declaration.
        assert_eq!(
            dwelling.primary_fossil_indicator_kwh_per_m2_year,
            Some(declared.primary_fossil_indicator_kwh_per_m2_year)
        );
        // Art. 3 lid 3 (p. 5): a utility label uses the declaration.
        sample.calculation_scope = CalculationScope::Utility;
        let utility = assess_building_performance(&sample);
        assert_eq!(
            utility.label_primary_fossil_indicator_kwh_per_m2_year,
            utility.primary_fossil_indicator_kwh_per_m2_year
        );
    }

    #[test]
    fn label_dwelling_type_follows_the_calculation_scope() {
        // Omgevingsregeling art. 5.11 lid 1 and 5.13 onder a: a logiesfunctie
        // niet in een logiesgebouw is labelled like a dwelling, with its
        // dwelling type, although its building function is not residential.
        let project: crate::ProjectInput = serde_json::from_value(json!({
            "id": "p", "name": "p", "buildingFunction": "other",
            "registration": {"buildingType": "vrijstaande woning"},
            "zones": [{"id": "z", "floorArea": 100.0, "volume": 250.0, "surfaces": []}]
        }))
        .unwrap();
        let mut derived = input();
        let general = crate::label_data::general_data(&project, Some(&derived));
        assert_eq!(general.dwelling_type.as_deref(), Some("vrijstaande woning"));
        derived.calculation_scope = CalculationScope::Utility;
        let general = crate::label_data::general_data(&project, Some(&derived));
        assert!(general.dwelling_type.is_none());
        // Without a kernel input the building function decides.
        assert!(crate::label_data::general_data(&project, None)
            .dwelling_type
            .is_none());
    }

    #[test]
    fn dwelling_a0_tests_the_label_value_not_beng2() {
        // Omgevingsregeling art. 5.11 lid 4 and lid 5 onder b: for a dwelling
        // the primary fossil energy of the label is computed with forfaitaire
        // values for area measures (EMGforf), and the A0 test checks that
        // value against annex IXa, not BENG 2 with the declaration.
        let mut sample = external_heat_sample(true);
        sample.external_supply.heating = Some(AnnexPRoute::Declared {
            primary_factor: 0.42,
            renewable_factor: 0.35,
            co2_kg_per_kwh: 0.05,
            declaration_reference: "BCRG EMG-verklaring".into(),
            measured_only: true,
        });
        sample.calculation_scope = CalculationScope::Residential;
        sample.bbl_function = Some(BblFunction::OtherResidential);
        sample.loss_area_m2 = Some(200.0);
        sample.loss_area_source_reference = Some("envelope".into());
        sample.permit_application_after_2026_05_29 = true;
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let label = result
            .label_primary_fossil_indicator_kwh_per_m2_year
            .unwrap();
        let beng2 = result.primary_fossil_indicator_kwh_per_m2_year.unwrap();
        assert!(label > beng2);
        let a0 = result.a0_check.as_ref().unwrap();
        // Annex IXa, other residential: 27. BENG 2 (26,29) would pass, the
        // label value with EMGforf (46,56) does not.
        assert_eq!(a0.primary_fossil_max_kwh_per_m2, 27.0);
        assert!(beng2 <= a0.primary_fossil_max_kwh_per_m2, "{beng2}");
        assert!(label > a0.primary_fossil_max_kwh_per_m2, "{label}");
        assert_eq!(a0.primary_fossil_meets, Some(false));
        assert_eq!(a0.eligible, Some(false));
        // Utility (art. 5.12 lid 4): the declaration is the label value, so
        // the A0 test keeps BENG 2.
        sample.calculation_scope = CalculationScope::Utility;
        sample.bbl_function = Some(BblFunction::Office);
        let utility = assess_building_performance(&sample);
        let a0 = utility.a0_check.as_ref().unwrap();
        let beng2 = utility.primary_fossil_indicator_kwh_per_m2_year.unwrap();
        assert_eq!(
            a0.primary_fossil_meets,
            Some(beng2 <= a0.primary_fossil_max_kwh_per_m2)
        );
    }

    #[test]
    fn annex_p_declaration_gives_two_scenarios() {
        let forfait = assess_building_performance(&external_heat_sample(false));
        let mut sample = external_heat_sample(true);
        let mismatch = assess_building_performance(&sample);
        assert!(mismatch
            .issues
            .iter()
            .any(|item| item.code == "external_heat_declaration_mismatch"));
        sample.external_supply.heating = Some(AnnexPRoute::Declared {
            primary_factor: 0.42,
            renewable_factor: 0.35,
            co2_kg_per_kwh: 0.05,
            declaration_reference: "BCRG EMG-verklaring".into(),
            measured_only: true,
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let heat = result.space_heating.annual_district_heat_kwh.unwrap();
        let ep = result.annual_primary_fossil_kwh.unwrap();
        let ep_forfait = forfait.annual_primary_fossil_kwh.unwrap();
        assert!((ep - (ep_forfait - heat * 0.9 + heat * 0.42)).abs() < 1e-6);
        let ren = result.annual_renewable_primary_kwh.unwrap();
        let ren_forfait = forfait.annual_renewable_primary_kwh.unwrap();
        assert!((ren - (ren_forfait + heat * 0.35)).abs() < 1e-6);
        let co2 = result.annual_co2_kg.unwrap();
        assert!((co2 - (forfait.annual_co2_kg.unwrap() - heat * 0.09 + heat * 0.05)).abs() < 1e-6);
        let external = result.external_supply.as_ref().unwrap();
        assert!(external.quality_declaration_used);
        assert!((external.forfait_primary_fossil_kwh.unwrap() - ep_forfait).abs() < 1e-6);
        let kinds: Vec<_> = result
            .indicators
            .as_ref()
            .unwrap()
            .scenarios
            .iter()
            .map(|item| item.kind)
            .collect();
        assert_eq!(
            kinds,
            [ScenarioKind::EmgDeclaration, ScenarioKind::EmgForfait]
        );
        assert!(!forfait.external_supply.unwrap().quality_declaration_used);
        // 9.84: a declaration on calculated values has f_prac = 0,95.
        if let Some(AnnexPRoute::Declared { measured_only, .. }) =
            sample.external_supply.heating.as_mut()
        {
            *measured_only = false;
        }
        let calculated = assess_building_performance(&sample);
        let ep_calculated = calculated.annual_primary_fossil_kwh.unwrap();
        assert!((ep_calculated - (ep + heat * 0.42 * (1.0 / 0.95 - 1.0))).abs() < 1e-6);
        // The EMG forfait scenario keeps f_prac = 1 (fixed factor 0,9).
        assert!(
            (calculated
                .external_supply
                .as_ref()
                .unwrap()
                .forfait_primary_fossil_kwh
                .unwrap()
                - ep_forfait)
                .abs()
                < 1e-6
        );
        if let Some(AnnexPRoute::Declared { measured_only, .. }) =
            sample.external_supply.heating.as_mut()
        {
            *measured_only = true;
        }
        // 5.39g: the renewable share counts Q_H;gen;out, not weighted by f_BACS.
        sample.calculation_scope = CalculationScope::Utility;
        let plain = assess_building_performance(&sample);
        sample.bacs_factor = 1.05;
        let weighted = assess_building_performance(&sample);
        assert_eq!(weighted.status, "calculated_unverified");
        assert!(
            (weighted.annual_renewable_primary_kwh.unwrap()
                - plain.annual_renewable_primary_kwh.unwrap())
            .abs()
                < 1e-6
        );
        assert!(
            weighted.annual_primary_fossil_kwh.unwrap() > plain.annual_primary_fossil_kwh.unwrap()
        );
    }

    #[test]
    fn edition_2024_books_warm_source_heat_with_eer_auxiliary_energy() {
        use crate::annex_p::SourceTemperatureClass;
        use crate::norm_versions::NormVersion;
        let mut sample = input();
        sample.norm_version = NormVersion::V2024;
        let forfait = crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
            installation_year: None,
            installation_year_reference: None,
            generator_id: "hp".into(),
            classification_source_reference: "system design".into(),
            scope: crate::forfait_heat_pump_draft::TableScope::ResidentialAtMost25Kw,
            source: TableSource::Collective15To20C,
            sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
            design_supply_temperature_c: Some(35.0),
            source_correction_factor: None,
            source_correction_reference: None,
            collective_groundwater_source_type: None,
            thermal_capacity_kw: Some(8.0),
            capacity_source_reference: Some("rated".into()),
            collective_building_installation: Some(false),
            row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
            high_efficiency_evidence: None,
            source_temperature_c: Some(17.0),
            source_temperature_evidence_reference: Some("design".into()),
            source_quality_declaration_reference: None,
            quality_declaration: None,
        };
        sample.space_heating.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: None,
            forfait,
            source_system: SourceSystem::CollectiveGroundwaterSurfaceOrAtLeast15C,
            source_system_reference: "aquifer".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        sample.heat_pump_renewable = Some(HeatPumpRenewableEvidence {
            source_below_20_c: true,
            exhaust_air_source: false,
            source_reference: "aquifer".into(),
            combined_outdoor_and_exhaust_air: false,
            outdoor_air_heat_fraction: None,
            outdoor_air_fraction_reference: None,
        });
        sample.external_supply.collective_heat_pump_source = Some(CollectiveHeatPumpSource {
            temperature_class: SourceTemperatureClass::Below20C,
            supplier_reference: "invoice".into(),
            realised_from_2013: None,
            annex_p: None,
        });
        let unknown = assess_building_performance(&sample);
        assert_eq!(
            unknown.status, "calculated_unverified",
            "{:?}",
            unknown.issues
        );
        let cop = unknown.space_heating.generation_efficiency.unwrap();
        let source: f64 = unknown
            .space_heating
            .monthly
            .iter()
            .map(|row| row.heat_pump_output_kwh * (1.0 - 1.0 / cop))
            .sum();
        assert!(source > 0.0);
        let used = |result: &BuildingPerformanceAssessment, carrier: &str| -> f64 {
            result
                .carriers
                .iter()
                .filter(|item| item.carrier == carrier)
                .map(|item| item.used_kwh)
                .sum()
        };
        // 9.6.3.1.3 (2024 p. 323): the source heat is booked as dh.
        assert!((used(&unknown, "dh") - source).abs() < 1e-6);
        // 9.6.8.1.1.2.3 (2024 p. 346): source electricity Q/EER, EER 16
        // when unknown and 23 for a source from 2013.
        sample
            .external_supply
            .collective_heat_pump_source
            .as_mut()
            .unwrap()
            .realised_from_2013 = Some(true);
        let recent = assess_building_performance(&sample);
        let difference = used(&unknown, "el") - used(&recent, "el");
        assert!((difference - (source / 16.0 - source / 23.0)).abs() < 1e-6);
        // The EER field does not exist in 2025+C1.
        sample.norm_version = NormVersion::V2025C1;
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| {
                item.code == "route_not_in_edition"
                    && item.path == "externalSupply.collectiveHeatPumpSource.realisedFrom2013"
            }));
    }

    #[test]
    fn collective_heat_pump_source_uses_its_own_factors() {
        use crate::annex_p::SourceTemperatureClass;
        let mut sample = input();
        let forfait = crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
            installation_year: None,
            installation_year_reference: None,
            generator_id: "hp".into(),
            classification_source_reference: "system design".into(),
            scope: crate::forfait_heat_pump_draft::TableScope::ResidentialAtMost25Kw,
            source: TableSource::Ground,
            sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
            design_supply_temperature_c: Some(35.0),
            source_correction_factor: Some(1.0),
            source_correction_reference: Some("table V.1".into()),
            collective_groundwater_source_type: None,
            thermal_capacity_kw: Some(8.0),
            capacity_source_reference: Some("rated".into()),
            collective_building_installation: Some(false),
            row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
            high_efficiency_evidence: None,
            source_temperature_c: None,
            source_temperature_evidence_reference: None,
            source_quality_declaration_reference: None,
            quality_declaration: None,
        };
        sample.space_heating.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: None,
            forfait,
            source_system: SourceSystem::CollectiveGround,
            source_system_reference: "district ground loop".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        sample.heat_pump_renewable = Some(HeatPumpRenewableEvidence {
            source_below_20_c: true,
            exhaust_air_source: false,
            source_reference: "ground loop".into(),
            combined_outdoor_and_exhaust_air: false,
            outdoor_air_heat_fraction: None,
            outdoor_air_fraction_reference: None,
        });
        let missing = assess_building_performance(&sample);
        assert!(missing
            .issues
            .iter()
            .any(|item| item.code == "collective_heat_pump_source_data_required"));
        sample.external_supply.collective_heat_pump_source = Some(CollectiveHeatPumpSource {
            temperature_class: SourceTemperatureClass::Below20C,
            supplier_reference: "invoice".into(),
            realised_from_2013: None,
            annex_p: None,
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let cop = result.space_heating.generation_efficiency.unwrap();
        let source: f64 = result
            .space_heating
            .monthly
            .iter()
            .map(|row| row.heat_pump_output_kwh * (1.0 - 1.0 / cop))
            .sum();
        assert!(source > 0.0);
        // 5.20: reported under carrier dh (no other external heat here).
        let listed: f64 = result
            .carriers
            .iter()
            .filter(|item| item.carrier == "dh")
            .map(|item| item.used_kwh)
            .sum();
        assert!((listed - source).abs() < 1e-6);
        // The ambient heat counts through f_Pren;dh;hp;in;bron (0,95).
        assert_eq!(result.annual_heat_pump_ambient_heat_kwh, Some(0.0));
        // Below 20 °C: no paired forfait scenario changes (one value in both).
        assert!(!result.external_supply.unwrap().quality_declaration_used);
    }

    #[test]
    fn heat_pump_ambient_heat_counts_as_renewable() {
        let mut sample = input();
        let forfait = crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
            installation_year: None,
            installation_year_reference: None,
            generator_id: "hp".into(),
            classification_source_reference: "system design".into(),
            scope: crate::forfait_heat_pump_draft::TableScope::ResidentialAtMost25Kw,
            source: TableSource::OutdoorAir,
            sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
            design_supply_temperature_c: Some(35.0),
            source_correction_factor: None,
            source_correction_reference: None,
            collective_groundwater_source_type: None,
            thermal_capacity_kw: Some(8.0),
            capacity_source_reference: Some("rated".into()),
            collective_building_installation: Some(false),
            row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
            high_efficiency_evidence: None,
            source_temperature_c: None,
            source_temperature_evidence_reference: None,
            source_quality_declaration_reference: None,
            quality_declaration: None,
        };
        sample.space_heating.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: None,
            forfait,
            source_system: SourceSystem::Individual,
            source_system_reference: "own unit".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        let missing = assess_building_performance(&sample);
        assert!(missing
            .issues
            .iter()
            .any(|item| item.code == "heat_pump_renewable_evidence_required"));
        sample.heat_pump_renewable = Some(HeatPumpRenewableEvidence {
            source_below_20_c: true,
            exhaust_air_source: false,
            source_reference: "outdoor air".into(),
            combined_outdoor_and_exhaust_air: false,
            outdoor_air_heat_fraction: None,
            outdoor_air_fraction_reference: None,
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let cop = result.space_heating.generation_efficiency.unwrap();
        let output: f64 = result
            .space_heating
            .monthly
            .iter()
            .map(|row| row.generator_output_kwh)
            .sum();
        let ambient = result.annual_heat_pump_ambient_heat_kwh.unwrap();
        assert!((ambient - output * (1.0 - 1.0 / cop)).abs() < 1e-6);
        assert_eq!(result.space_heating.annual_natural_gas_kwh, Some(0.0));
        sample
            .heat_pump_renewable
            .as_mut()
            .unwrap()
            .exhaust_air_source = true;
        let contradiction = assess_building_performance(&sample);
        assert!(contradiction
            .issues
            .iter()
            .any(|item| item.code == "heat_pump_source_contradiction"));

        // 5.32: outdoor air plus exhaust air counts only the outdoor share.
        let evidence = sample.heat_pump_renewable.as_mut().unwrap();
        evidence.exhaust_air_source = false;
        evidence.combined_outdoor_and_exhaust_air = true;
        let unknown = assess_building_performance(&sample);
        assert_eq!(unknown.annual_heat_pump_ambient_heat_kwh, Some(0.0));
        let evidence = sample.heat_pump_renewable.as_mut().unwrap();
        evidence.outdoor_air_heat_fraction = Some(0.4);
        evidence.outdoor_air_fraction_reference = Some("quality declaration".into());
        let combined = assess_building_performance(&sample);
        let ambient_combined = combined.annual_heat_pump_ambient_heat_kwh.unwrap();
        assert!((ambient_combined - 0.4 * ambient).abs() < 1e-6);
    }

    #[test]
    fn rejects_unsupported_or_incomplete_input_without_numbers() {
        let mut sample = input();
        sample.battery_storage_present = true;
        sample.production_inventory_complete = false;
        sample.declared_uses[1].carrier = Carrier::Gas;
        sample.declared_uses.push(DeclaredUse {
            id: "light".into(),
            service: Service::Lighting,
            carrier: Carrier::El,
            monthly_kwh: vec![1.0; 12],
            source_reference: "x".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(result.primary_fossil_indicator_kwh_per_m2_year.is_none());
        assert!(result.carriers.is_empty());
        let codes: Vec<_> = result.issues.iter().map(|item| item.code).collect();
        for code in [
            "storage_capacity_required",
            "production_inventory_incomplete",
            "service_carrier_must_be_electricity",
            "residential_lighting_must_be_omitted",
        ] {
            assert!(codes.contains(&code), "{code} missing in {codes:?}");
        }
    }

    #[test]
    fn heating_chp_electricity_is_non_renewable_own_production() {
        use crate::space_heating_chain::{ChpGenerator, OtherGeneratorAuxiliary};
        let mut sample = input();
        sample.on_site_production.clear();
        let base = assess_building_performance(&sample);
        sample.space_heating.generator = Generator::Chp(ChpGenerator {
            declared_efficiencies: None,
            chp: Some(crate::space_cooling::ChpClass {
                power_kw: 50.0,
                built_after_2006: true,
                hre_declared: false,
                low_temperature: false,
            }),
            method1: None,
            auxiliary: Some(OtherGeneratorAuxiliary {
                electrically_connected_devices: 1,
                nominal_power_kw: Some(80.0),
                source_reference: "datasheet".into(),
            }),
            equipment_reference: "CHP datasheet".into(),
        });
        // Air heating: no hydronic pump input needed for this booking test.
        sample.space_heating.emission.system = crate::heating_emission::EmissionSystem::AirHeating;
        sample.space_heating.emission.balancing =
            crate::heating_emission::HydronicBalancing::NotApplicable;
        let chp = assess_building_performance(&sample);
        assert_eq!(chp.status, "calculated_unverified", "{:?}", chp.issues);
        let produced: f64 = chp
            .electricity_balance
            .iter()
            .map(|month| month.produced_kwh)
            .sum();
        let expected: f64 = chp
            .space_heating
            .monthly
            .iter()
            .map(|row| row.chp_electricity_kwh)
            .sum();
        assert!(expected > 0.0);
        assert!((produced - expected).abs() < 1e-6);
        // 5.14b: CHP electricity is not renewable.
        assert_eq!(
            chp.annual_renewable_primary_kwh,
            base.annual_renewable_primary_kwh
                .map(|_| chp.annual_renewable_primary_kwh.unwrap())
        );
        assert!(
            chp.annual_renewable_primary_kwh.unwrap()
                <= base.annual_renewable_primary_kwh.unwrap() + 1e-9
        );
        // Omgevingsregeling art. 5.13a lid 1 onder h: the label element is
        // the renewable production, so micro-CHP electricity stays out of it
        // (this sample has no PV).
        let renewable: f64 = chp
            .electricity_balance
            .iter()
            .map(|month| month.produced_renewable_kwh)
            .sum();
        assert!(renewable.abs() < 1e-9, "{renewable}");
        let elements = crate::label_data::LabelElements::from_performance(&chp);
        assert_eq!(elements.renewable_production_kwh, Some(0.0));
        // With PV the element is the PV yield only, not PV plus CHP.
        let mut with_pv = sample.clone();
        with_pv.on_site_production = input().on_site_production;
        let pv = assess_building_performance(&with_pv);
        let pv_renewable: f64 = pv
            .electricity_balance
            .iter()
            .map(|month| month.produced_renewable_kwh)
            .sum();
        let pv_total: f64 = pv
            .electricity_balance
            .iter()
            .map(|month| month.produced_kwh)
            .sum();
        assert!(pv_renewable > 0.0);
        assert!((pv_total - pv_renewable - expected).abs() < 1e-6);
        assert_eq!(
            crate::label_data::LabelElements::from_performance(&pv).renewable_production_kwh,
            Some(pv_renewable)
        );
    }

    #[test]
    fn zeb_direct_use_is_area_weighted_for_mixed_use() {
        use crate::bbl_requirements::{BblFunction, BblFunctionArea};
        let mut sample = input();
        sample.bbl_functions = vec![
            BblFunctionArea {
                function: BblFunction::Office,
                area_m2: 50.0,
            },
            BblFunctionArea {
                function: BblFunction::Education,
                area_m2: 50.0,
            },
        ];
        // Text under table AB.1: July 0,5·0,15 + 0,5·0,01; January 0,55.
        // Dwellings and utility are never weighted together (§5.3.1).
        let f = zeb_direct_use_fraction(&sample);
        assert!((f[6] - 0.08).abs() < 1e-12);
        assert!((f[0] - 0.55).abs() < 1e-12);

        // A holiday home ('andere logiesfunctie') is Woningbouw (table 6.1,
        // p. 136): the first column of table AB.1, January 0,75.
        sample.bbl_functions = vec![BblFunctionArea {
            function: BblFunction::OtherLodging,
            area_m2: 80.0,
        }];
        let f = zeb_direct_use_fraction(&sample);
        assert!((f[0] - 0.75).abs() < 1e-12, "{f:?}");
    }

    #[test]
    fn pfhrd_needs_a_gas_boiler_heating_the_building() {
        // 13.156a: the heating gas belongs to the combi only for a gas
        // boiler; other heating gives no PFHRD gas.
        let sample = input();
        assert!(matches!(
            sample.space_heating.generator,
            Generator::GasBoiler(_)
        ));
        assert!(heating_by_gas_boiler(&sample.space_heating.generator));
        let gas = assess_building_performance(&sample);
        assert!(hot_water_extras(&sample, &gas.space_heating)
            .combi_space_heating_gas_kwh
            .is_some());
        let mut electric = sample.clone();
        electric.space_heating.generator = Generator::ElectricResistance(
            crate::space_heating_chain::ElectricResistanceGenerator {
                equipment_reference: "panel heaters".into(),
                auxiliary: None,
            },
        );
        assert!(!heating_by_gas_boiler(&electric.space_heating.generator));
        assert!(hot_water_extras(&electric, &gas.space_heating)
            .combi_space_heating_gas_kwh
            .is_none());
    }

    #[test]
    fn zeb_month_follows_annex_ab() {
        // January dwelling: 300 kWh use, 100 kWh PV, gas 1000 kWh.
        // AB.65: MAX[0,75·100; 0,3·300] = 90 ≤ 100 → 90; no battery.
        let (p, c) = zeb_month(
            0.75,
            false,
            300.0,
            100.0,
            0.0,
            1000.0,
            0.0,
            0.0,
            0.0,
            ZebHeatTemperature::AtLeast60,
            0.0,
            0.0,
        );
        let delivered = 300.0 - 90.0;
        let exported = 100.0 - 90.0;
        assert!((p - (delivered * 1.35 + 1000.0 - exported)).abs() < 1e-9);
        assert!((c - (delivered * 0.268 + 1000.0 * 0.218 - exported * 0.268 / 1.35)).abs() < 1e-9);
        // July with a battery: f_du 0,15; direct = MAX[60; 90] → min(400) = 90,
        // BAT_in = min(0,3·400; 300 − 90; 400 − 90) = 120, out 102.
        let (p, _) = zeb_month(
            0.15,
            true,
            300.0,
            400.0,
            0.0,
            0.0,
            0.0,
            0.0,
            50.0,
            ZebHeatTemperature::From40To60,
            0.0,
            0.0,
        );
        let delivered = 300.0 - 90.0 - 102.0;
        let exported = 400.0 - 90.0 - 120.0;
        assert!((p - (delivered * 1.35 + 50.0 * 0.29 - exported)).abs() < 1e-9);
    }

    #[test]
    fn standard_insulation_follows_5_3_2() {
        // Ground-bound after 1945: 43 below A_ls/A_g 1,0, then 40 per unit.
        assert_eq!(standard_insulation(false, 1975, 80.0, 100.0), Some(43.0));
        assert_eq!(standard_insulation(false, 1975, 150.0, 100.0), Some(63.0));
        // An exact half rounds up: 60 + 105·(68/56 − 1) = 82,5 → 83 (in f64
        // the value lands just below 82,5).
        assert_eq!(standard_insulation(false, 1930, 68.0, 56.0), Some(83.0));
        // Up to 1945: 60 + 105·(x − 1).
        assert_eq!(standard_insulation(false, 1945, 120.0, 100.0), Some(81.0));
        // Apartment building: 95/70 up to 1945, 45/45 after.
        assert_eq!(standard_insulation(true, 1930, 200.0, 100.0), Some(165.0));
        assert_eq!(standard_insulation(true, 2000, 133.0, 100.0), Some(60.0));
        assert_eq!(standard_insulation(true, 2000, 0.0, 100.0), None);
    }

    #[test]
    fn chapter_5_indicators_are_reported() {
        let mut sample = input();
        sample.construction_year = Some(1975);
        sample.loss_area_m2 = Some(150.0);
        sample.loss_area_source_reference = Some("synthetic plan".into());
        sample.fossil_appliances_outside_calculation = Some(false);
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let indicators = result.chapter5.as_ref().unwrap();
        // 5.28 = Σ 5.39a–h.
        assert!(
            (indicators.renewable_by_carrier.total()
                - result.annual_renewable_primary_kwh.unwrap())
            .abs()
                < 1e-6
        );
        assert!(indicators.renewable_by_carrier.electricity > 0.0);
        // 5.3a/5.3b: need without recoverable losses, rounded up to 0,01.
        let net: f64 = std::iter::once(&result.space_heating.demand)
            .chain(&result.space_heating.additional_zone_demands)
            .map(|zone| zone.annual_heating_need_without_recoverable_kwh.unwrap())
            .sum();
        let expected = (net / 100.0 * 100.0).ceil() / 100.0;
        assert!((indicators.heating_need_kwh_per_m2 - expected).abs() < 1e-9);
        // §5.3.2 ground-bound dwelling after 1945, A_ls/A_g 1,5: 63.
        assert_eq!(indicators.standard_insulation_kwh_per_m2, Some(63.0));
        assert_eq!(
            indicators.meets_standard_insulation,
            Some(indicators.heating_need_kwh_per_m2 <= 63.0)
        );
        // 5.17a: delivered electricity; 5.19a gas in m³aeq.
        let delivered = |code: &str| -> f64 {
            result
                .carriers
                .iter()
                .filter(|row| row.carrier == code)
                .map(|row| row.delivered_kwh)
                .sum()
        };
        assert!((indicators.delivered_electricity_kwh - delivered("el")).abs() < 1e-9);
        assert!((indicators.delivered_other_m3_aeq - delivered("gas") * 3.6 / 35.17).abs() < 1e-9);
        assert_eq!(indicators.delivered_external_gj, 0.0);
        // §5.5.7: gas is burnt on site.
        assert_eq!(indicators.locally_carbon_free, Some(false));
        // 5.3h: E_Final per m², rounded up.
        let final_kwh = result.annual_final_energy_kwh.unwrap();
        assert!(indicators.final_energy_kwh_per_m2 >= final_kwh / 100.0);
        assert!(indicators.final_energy_kwh_per_m2 - final_kwh / 100.0 < 0.01);
        // Table 5.7 applies to utility buildings only.
        assert!(indicators.renovation_standard_kwh_per_m2.is_none());
        assert_eq!(
            indicators.renewable_indicator_kwh_per_m2,
            result.indicators.as_ref().unwrap().scenarios[0].renewable_indicator_kwh_per_m2_year
        );
    }

    #[test]
    fn final_energy_sums_carriers_and_wind_is_zero() {
        let mut sample = input();
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        // 5.57/5.58: Σ E_EPus per carrier, own production not netted.
        let used: f64 = result.carriers.iter().map(|row| row.used_kwh).sum();
        assert!((result.annual_final_energy_kwh.unwrap() - used).abs() < 1e-9);
        let by_carrier: f64 = result
            .final_energy_by_carrier
            .iter()
            .map(|item| item.annual_kwh)
            .sum();
        assert!((by_carrier - used).abs() < 1e-9);
        // No solar thermal: E_Final;EED = E_Final (5.60).
        assert_eq!(
            result.annual_final_energy_eed_kwh,
            result.annual_final_energy_kwh
        );
        // 16.17: declared wind production is not allowed.
        sample.on_site_production[0].kind = ProductionKind::Wind;
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "wind_production_not_determinable"));
    }

    #[test]
    fn calculated_pv_adds_to_declared_production() {
        let mut sample = input();
        // Mixing both PV routes is rejected; start without declared PV.
        sample.on_site_production.clear();
        let base = assess_building_performance(&sample);
        sample.pv_systems.push(PvSystem {
            id: "roof-pv".into(),
            peak_power: crate::pv::PeakPower::Panels {
                panel_peak_power_w: 300.0,
                panel_count: 10,
            },
            azimuth_deg: 180.0,
            tilt_deg: 35.0,
            mounting: crate::pv::PvMounting::ModeratelyVentilated,
            obstruction_factors: vec![1.0],
            obstruction: None,
            collective: None,
            pvt: None,
            source_reference: "datasheet".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let pv: f64 = monthly_yield_kwh(&sample.pv_systems[0], 100.0).iter().sum();
        let delta = result.annual_renewable_primary_kwh.unwrap()
            - base.annual_renewable_primary_kwh.unwrap();
        assert!((delta - pv * 1.45).abs() < 1e-6);
        let fossil_delta =
            base.annual_primary_fossil_kwh.unwrap() - result.annual_primary_fossil_kwh.unwrap();
        assert!((fossil_delta - pv * 1.45).abs() < 1e-6);
    }

    #[test]
    fn combi_micro_chp_is_evaluated_once_and_split_by_output() {
        use crate::domestic_hot_water::{
            HotWaterChp, HotWaterEmission, HotWaterGenerator, HotWaterNeed, ServedTaps,
        };
        use crate::micro_chp::{
            hot_water_operating_hours, micro_chp_month, ChpTestPoint, MicroChp, MicroChpFuel,
            MicroChpLocation, MicroChpType,
        };
        let product = MicroChp {
            kind: MicroChpType::StirlingEngine,
            fuel: MicroChpFuel::NaturalGas,
            location: MicroChpLocation::InstallationRoom,
            hydraulics: None,
            full_load: ChpTestPoint {
                thermal_power_kw: 20.0,
                electric_power_kw: None,
                thermal_efficiency: None,
                electric_efficiency: None,
                auxiliary_power_kw: Some(0.10),
            },
            chp_only: ChpTestPoint {
                thermal_power_kw: 6.0,
                electric_power_kw: Some(1.0),
                thermal_efficiency: Some(0.80),
                electric_efficiency: None,
                auxiliary_power_kw: Some(0.06),
            },
            standby_loss_kw: None,
            pilot_kw: None,
            standby_electric_kw: None,
            standby_auxiliary_kw: Some(0.01),
            net_production_measured: false,
            storage: None,
            test_report_reference: "EN 50465 report".into(),
        };
        let mut sample = input();
        sample.on_site_production.clear();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        sample.space_heating.generator = Generator::Chp(crate::space_heating_chain::ChpGenerator {
            declared_efficiencies: None,
            chp: None,
            method1: Some(product.clone()),
            auxiliary: None,
            equipment_reference: "micro-CHP".into(),
        });
        // Air heating: no hydronic pump input needed for this booking test.
        sample.space_heating.emission.system = crate::heating_emission::EmissionSystem::AirHeating;
        sample.space_heating.emission.balancing =
            crate::heating_emission::HydronicBalancing::NotApplicable;
        sample.hot_water = Some(HotWaterSystem {
            declared_share: None,
            connected_taps: None,
            unheated_reduction_factor: None,
            need: HotWaterNeed::Residential {
                dwelling_count: 1,
                source_reference: "one dwelling".into(),
            },
            emission: HotWaterEmission::Residential {
                served: ServedTaps::KitchenAndBathroom,
                kitchen_length_m: Some(1.0),
                kitchen_pipe_diameter: None,
                bathroom_length_m: Some(1.0),
                source_reference: "drawing".into(),
            },
            shower_heat_recovery: None,
            circulation: None,
            storage: Vec::new(),
            delivery_sets: None,
            boiling_water_tap: false,
            generator: HotWaterGenerator::Chp(Box::new(HotWaterChp {
                declared_efficiencies: None,
                chp: None,
                method1: Some(product.clone()),
                also_space_heating: true,
                auxiliary: None,
                equipment_reference: "micro-CHP".into(),
            })),
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let hot_water = result.hot_water.as_ref().unwrap();
        assert!(hot_water.combi_chp_heating.is_some());
        // January: one 9.6.6.2 month on Q_H + Q_W with t_H;op + t_W;op.
        let row = &result.space_heating.monthly[0];
        let q_h = row.chp_thermal_output_kwh;
        let q_w = hot_water.months[0].generator_output_kwh;
        let t_w = hot_water_operating_hours(&product, q_w, 1.0, 1.0, 744.0);
        let joint = micro_chp_month(
            &product,
            q_h + q_w,
            (row.chp_operating_hours + t_w).min(744.0),
            744.0,
            1.0,
            false,
        )
        .unwrap();
        let heating_share = q_h / (q_h + q_w);
        assert!((row.chp_input_kwh - joint.input_kwh * heating_share).abs() < 1e-6);
        assert!((row.natural_gas_kwh - joint.input_kwh * heating_share).abs() < 1e-6);
        assert!((row.chp_electricity_kwh - joint.electricity_kwh * heating_share).abs() < 1e-6);
        // The stand-by loss is booked once: less than two separate months.
        let alone_h =
            micro_chp_month(&product, q_h, row.chp_operating_hours, 744.0, 1.0, false).unwrap();
        let alone_w = micro_chp_month(&product, q_w, t_w, 744.0, 1.0, false).unwrap();
        assert!(joint.input_kwh < alone_h.input_kwh + alone_w.input_kwh);

        let mut missing_heating = sample.clone();
        missing_heating.space_heating.generator = input().space_heating.generator;
        let missing = assess_building_performance(&missing_heating);
        assert_eq!(missing.status, "invalid");
        assert!(missing.annual_primary_fossil_kwh.is_none());
        assert!(missing.issues.iter().any(|item| {
            item.code == "hot_water_combi_chp_heating_source_required" && item.path == "hotWater"
        }));

        let mut additional_only = missing_heating.clone();
        additional_only
            .additional_hot_water_systems
            .push(additional_only.hot_water.take().unwrap());
        let missing_additional = assess_building_performance(&additional_only);
        assert_eq!(missing_additional.status, "invalid");
        assert!(missing_additional.annual_primary_fossil_kwh.is_none());
        assert!(missing_additional.issues.iter().any(|item| {
            item.code == "hot_water_combi_chp_heating_source_required"
                && item.path == "additionalHotWaterSystems[0]"
        }));

        let mut different_product = sample.clone();
        if let HotWaterGenerator::Chp(chp) =
            &mut different_product.hot_water.as_mut().unwrap().generator
        {
            chp.method1.as_mut().unwrap().standby_loss_kw = Some(0.2);
        }
        let mismatched = assess_building_performance(&different_product);
        assert_eq!(mismatched.status, "invalid");
        assert!(mismatched.annual_primary_fossil_kwh.is_none());
        assert!(mismatched.issues.iter().any(|item| {
            item.code == "hot_water_combi_chp_product_mismatch"
                && item.path == "hotWater.generator.method1"
        }));

        let mut different_evidence = sample.clone();
        if let HotWaterGenerator::Chp(chp) =
            &mut different_evidence.hot_water.as_mut().unwrap().generator
        {
            chp.method1.as_mut().unwrap().test_report_reference = "second report".into();
        }
        let evidence = assess_building_performance(&different_evidence);
        assert_eq!(
            evidence.status, "calculated_unverified",
            "{:?}",
            evidence.issues
        );
        assert_eq!(
            evidence.annual_primary_fossil_kwh,
            result.annual_primary_fossil_kwh
        );

        let mut explicit_defaults = sample.clone();
        if let HotWaterGenerator::Chp(chp) =
            &mut explicit_defaults.hot_water.as_mut().unwrap().generator
        {
            let product = chp.method1.as_mut().unwrap();
            product.standby_loss_kw = Some(crate::micro_chp::DEFAULT_STANDBY_LOSS_KW);
            product.pilot_kw = Some(0.0);
            product.standby_electric_kw = Some(0.0);
        }
        let defaulted = assess_building_performance(&explicit_defaults);
        assert_eq!(
            defaulted.status, "calculated_unverified",
            "{:?}",
            defaulted.issues
        );
        assert_eq!(
            defaulted.annual_primary_fossil_kwh,
            result.annual_primary_fossil_kwh
        );

        let mut nested_product = different_product.clone();
        let water = nested_product.hot_water.as_mut().unwrap();
        let linked = water.generator.clone();
        if let HotWaterGenerator::Chp(chp) = &mut water.generator {
            chp.also_space_heating = false;
        }
        water
            .additional_generators
            .push(crate::domestic_hot_water::AdditionalHotWaterGenerator {
                generator: linked,
                nominal_power_kw: None,
                exhaust_air: None,
                declared_share: None,
                equipment_reference: "linked second generator".into(),
            });
        let nested = assess_building_performance(&nested_product);
        assert_eq!(nested.status, "invalid");
        assert!(nested.annual_primary_fossil_kwh.is_none());
        assert!(nested.issues.iter().any(|item| {
            item.code == "hot_water_combi_chp_product_mismatch"
                && item.path == "hotWater.additionalGenerators[0].generator.method1"
        }));

        let mut one_chp_with_boiler = sample.clone();
        one_chp_with_boiler.space_heating.generator =
            Generator::Multiple(Box::new(crate::space_heating_chain::MultipleGenerators {
                generators: vec![
                    crate::space_heating_chain::PreferredGenerator {
                        preference: 1,
                        nominal_power_kw: 6.0,
                        generator: sample.space_heating.generator.clone(),
                    },
                    crate::space_heating_chain::PreferredGenerator {
                        preference: 2,
                        nominal_power_kw: 24.0,
                        generator: input().space_heating.generator,
                    },
                ],
                added_preferred_generator: false,
                estimated_beta: Vec::new(),
                source_reference: "CHP with supplementary boiler".into(),
            }));
        let supported = assess_building_performance(&one_chp_with_boiler);
        assert_eq!(
            supported.status, "calculated_unverified",
            "{:?}",
            supported.issues
        );
        assert!(supported.annual_primary_fossil_kwh.is_some());

        let mut two_heating_chp = sample.clone();
        let heating_chp = two_heating_chp.space_heating.generator.clone();
        two_heating_chp.space_heating.generator =
            Generator::Multiple(Box::new(crate::space_heating_chain::MultipleGenerators {
                generators: vec![1, 2]
                    .into_iter()
                    .map(
                        |preference| crate::space_heating_chain::PreferredGenerator {
                            preference,
                            nominal_power_kw: 6.0,
                            generator: heating_chp.clone(),
                        },
                    )
                    .collect(),
                added_preferred_generator: false,
                estimated_beta: Vec::new(),
                source_reference: "two heating CHP units".into(),
            }));
        let duplicate_heating = assess_building_performance(&two_heating_chp);
        assert_eq!(duplicate_heating.status, "invalid");
        assert!(duplicate_heating.annual_primary_fossil_kwh.is_none());
        assert!(duplicate_heating.issues.iter().any(|item| {
            item.code == "hot_water_combi_chp_multiple_heating_units_unsupported"
                && item.path == "spaceHeating.generator"
        }));

        // A second hot-water system linked to the same heating CHP would
        // create another heating share, while the merge retains only one.
        let mut second = sample.hot_water.clone().unwrap();
        let first = sample.hot_water.as_mut().unwrap();
        first.connected_taps = Some(crate::domestic_hot_water::ConnectedTaps {
            bathrooms: 1,
            kitchens: 0,
        });
        if let HotWaterEmission::Residential { served, .. } = &mut first.emission {
            *served = ServedTaps::BathroomOnly;
        }
        second.connected_taps = Some(crate::domestic_hot_water::ConnectedTaps {
            bathrooms: 0,
            kitchens: 1,
        });
        if let HotWaterEmission::Residential { served, .. } = &mut second.emission {
            *served = ServedTaps::KitchenOnly;
        }
        sample.additional_hot_water_systems.push(second);
        let duplicate = assess_building_performance(&sample);
        assert_eq!(duplicate.status, "invalid");
        assert!(duplicate.annual_primary_fossil_kwh.is_none());
        assert!(duplicate.issues.iter().any(|item| {
            item.code == "hot_water_multiple_combi_chp_links_unsupported"
                && item.path == "additionalHotWaterSystems"
        }));
    }

    #[test]
    fn pvt_parts_are_cross_checked() {
        let mut sample = input();
        let codes = |sample: &BuildingPerformanceInput| -> Vec<&'static str> {
            pvt_warnings(sample)
                .into_iter()
                .map(|item| item.code)
                .collect()
        };
        assert!(codes(&sample).is_empty());
        sample.pv_systems.push(PvSystem {
            id: "pvt".into(),
            peak_power: crate::pv::PeakPower::Panels {
                panel_peak_power_w: 300.0,
                panel_count: 4,
            },
            azimuth_deg: 180.0,
            tilt_deg: 35.0,
            mounting: crate::pv::PvMounting::ModeratelyVentilated,
            obstruction_factors: vec![1.0],
            obstruction: None,
            collective: None,
            pvt: Some(crate::pv::PvtCover::Unglazed),
            source_reference: "datasheet".into(),
        });
        // An electrical PVT part without any thermal part.
        assert_eq!(codes(&sample), vec!["pvt_without_thermal_part"]);
    }

    #[test]
    fn circulation_defaults_with_extreme_efficiency_are_flagged() {
        use crate::domestic_hot_water::{
            Circulation, CirculationPump, HotWaterEmission, HotWaterGenerator, HotWaterNeed,
            PipeInsulation, PumpControl, ServedTaps,
        };
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let circulation = Circulation {
            outer_diameter_mm: None,
            insulation: PipeInsulation::None,
            declared_psi_w_per_mk: None,
            calculated_psi: None,
            fittings_insulated: false,
            length_m: None,
            unheated_length_m: None,
            unheated_ambient_c: None,
            floor_count: 3,
            sport_hall_area_m2: 0.0,
            connected_dwellings: None,
            pump: CirculationPump {
                control: PumpControl::UncontrolledOrUnknown,
                label_power_kw: None,
                energy_efficiency_index: None,
            },
            source_reference: "defaults".into(),
        };
        sample.hot_water = Some(HotWaterSystem {
            declared_share: None,
            connected_taps: None,
            unheated_reduction_factor: None,
            need: HotWaterNeed::Residential {
                dwelling_count: 1,
                source_reference: "one dwelling".into(),
            },
            emission: HotWaterEmission::Residential {
                served: ServedTaps::KitchenAndBathroom,
                kitchen_length_m: Some(1.0),
                kitchen_pipe_diameter: None,
                bathroom_length_m: Some(1.0),
                source_reference: "drawing".into(),
            },
            shower_heat_recovery: None,
            circulation: Some(circulation.clone()),
            storage: Vec::new(),
            delivery_sets: None,
            boiling_water_tap: false,
            generator: HotWaterGenerator::ElectricInstantaneous,
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
        });
        let efficiency = |result: &BuildingPerformanceAssessment| {
            let months = &result.hot_water.as_ref().unwrap().months;
            let emission: f64 = months.iter().map(|month| month.emission_input_kwh).sum();
            let loss: f64 = months.iter().map(|month| month.circulation_loss_kwh).sum();
            emission / (emission + loss)
        };
        let flagged = |result: &BuildingPerformanceAssessment| {
            result
                .warnings
                .iter()
                .any(|item| item.code == "hot_water_circulation_defaults_low_efficiency")
        };
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let eta = efficiency(&result);
        assert!(eta < CIRCULATION_EFFICIENCY_WARNING, "{eta}");
        assert!(flagged(&result));
        // The same loss with a measured length and diameter is not flagged.
        let mut measured = circulation;
        measured.length_m = Some(200.0);
        measured.outer_diameter_mm = Some(15.0);
        sample.hot_water.as_mut().unwrap().circulation = Some(measured);
        let result = assess_building_performance(&sample);
        assert!(!flagged(&result));
    }

    #[test]
    fn hot_water_chp_electricity_is_own_production() {
        use crate::domestic_hot_water::{
            HotWaterChp, HotWaterEmission, HotWaterGenerator, HotWaterNeed, ServedTaps,
        };
        let mut sample = input();
        sample.on_site_production.clear();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        sample.hot_water = Some(HotWaterSystem {
            declared_share: None,
            connected_taps: None,
            unheated_reduction_factor: None,
            need: HotWaterNeed::Residential {
                dwelling_count: 1,
                source_reference: "one dwelling".into(),
            },
            emission: HotWaterEmission::Residential {
                served: ServedTaps::KitchenAndBathroom,
                kitchen_length_m: Some(1.0),
                kitchen_pipe_diameter: None,
                bathroom_length_m: Some(1.0),
                source_reference: "drawing".into(),
            },
            shower_heat_recovery: None,
            circulation: None,
            storage: Vec::new(),
            delivery_sets: None,
            boiling_water_tap: false,
            generator: HotWaterGenerator::Chp(Box::new(HotWaterChp {
                declared_efficiencies: None,
                chp: Some(crate::space_cooling::ChpClass {
                    power_kw: 50.0,
                    built_after_2006: true,
                    hre_declared: false,
                    low_temperature: false,
                }),
                method1: None,
                also_space_heating: false,
                auxiliary: None,
                equipment_reference: "CHP plate".into(),
            })),
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let hot_water = result.hot_water.as_ref().unwrap();
        let expected: f64 = result
            .space_heating
            .monthly
            .iter()
            .map(|row| row.chp_electricity_kwh)
            .sum::<f64>()
            + hot_water
                .months
                .iter()
                .map(|month| month.chp_electricity_kwh)
                .sum::<f64>();
        assert!(expected > 0.0);
        let produced: f64 = result
            .electricity_balance
            .iter()
            .map(|month| month.produced_kwh)
            .sum();
        assert!((produced - expected).abs() < 1e-6);
    }

    #[test]
    fn calculated_hot_water_replaces_declared_use_and_blocks_double_count() {
        use crate::domestic_hot_water::{
            GasAppliance, HotWaterEmission, HotWaterGenerator, HotWaterNeed, ServedTaps,
        };
        let mut sample = input();
        let system = HotWaterSystem {
            declared_share: None,
            need: HotWaterNeed::Residential {
                dwelling_count: 1,
                source_reference: "one dwelling".into(),
            },
            emission: HotWaterEmission::Residential {
                served: ServedTaps::KitchenAndBathroom,
                kitchen_length_m: Some(1.0),
                kitchen_pipe_diameter: None,
                bathroom_length_m: Some(1.0),
                source_reference: "drawing".into(),
            },
            shower_heat_recovery: None,
            circulation: None,
            storage: Vec::new(),
            delivery_sets: None,
            boiling_water_tap: false,
            generator: HotWaterGenerator::GasAppliance {
                appliance: GasAppliance::CombiGaskeurHrCw,
                measured_class: Some(crate::domestic_hot_water::ApplicationClass::Class1),
                kitchen_only: false,
                declared: None,
                annex_t: None,
                annex_t_conditions: None,
            },
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
            connected_taps: None,
            unheated_reduction_factor: None,
        };
        sample.hot_water = Some(system.clone());
        let doubled = assess_building_performance(&sample);
        assert!(doubled
            .issues
            .iter()
            .any(|item| item.code == "hot_water_double_count"));
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let gas: f64 = result
            .carriers
            .iter()
            .filter(|item| item.carrier == "gas")
            .map(|item| item.used_kwh)
            .sum();
        // Short draw-off lines (η_em = 1) and class 1 (c_W;gen = 1).
        let expected = result.space_heating.annual_natural_gas_kwh.unwrap() + 856.0 * 2.28 / 0.675;
        assert!((gas - expected).abs() < 1e-6);
    }

    #[test]
    fn solar_water_heating_counts_as_renewable_and_combi_feeds_the_node() {
        use crate::domestic_hot_water::{
            GasAppliance, HotWaterEmission, HotWaterGenerator, HotWaterNeed, ServedTaps,
        };
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let mut system = HotWaterSystem {
            declared_share: None,
            need: HotWaterNeed::Residential {
                dwelling_count: 1,
                source_reference: "one dwelling".into(),
            },
            emission: HotWaterEmission::Residential {
                served: ServedTaps::KitchenAndBathroom,
                kitchen_length_m: Some(1.0),
                kitchen_pipe_diameter: None,
                bathroom_length_m: Some(1.0),
                source_reference: "drawing".into(),
            },
            shower_heat_recovery: None,
            circulation: None,
            storage: Vec::new(),
            delivery_sets: None,
            boiling_water_tap: false,
            generator: HotWaterGenerator::GasAppliance {
                appliance: GasAppliance::CombiGaskeurHrCw,
                measured_class: Some(crate::domestic_hot_water::ApplicationClass::Class1),
                kitchen_only: false,
                declared: None,
                annex_t: None,
                annex_t_conditions: None,
            },
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
            connected_taps: None,
            unheated_reduction_factor: None,
        };
        sample.hot_water = Some(system.clone());
        let plain = assess_building_performance(&sample);
        assert_eq!(plain.status, "calculated_unverified", "{:?}", plain.issues);
        let heater: crate::solar_thermal::SolarWaterHeater =
            serde_json::from_value(serde_json::json!({
                "id": "roof", "solarUse": "water_heating",
                "method": {"method": "calculated", "solarType": "preheater",
                    "collectors": {"moduleAreaM2": 2.0, "moduleCount": 2, "orientation": "south",
                        "tiltDeg": 45.0, "obstruction": {"method": "minimal"},
                        "efficiency": {"method": "forfait", "collector": "glazed"},
                        "loopPipes": {"method": "forfait"}},
                    "storage": {"totalVolumeL": 200.0, "loss": {"method": "label", "label": "b"}}},
                "sourceReference": "datasheet"
            }))
            .unwrap();
        system.solar = vec![heater.clone()];
        sample.hot_water = Some(system.clone());
        let solar = assess_building_performance(&sample);
        assert_eq!(solar.status, "calculated_unverified", "{:?}", solar.issues);
        let hot_water = solar.hot_water.as_ref().unwrap();
        let solar_heat = hot_water.annual_solar_renewable_kwh;
        assert!(solar_heat > 0.0);
        // 5.39d: f_Pren;renheat on the solar heat; the pump adds electricity.
        let gain = solar.annual_renewable_primary_kwh.unwrap()
            - plain.annual_renewable_primary_kwh.unwrap();
        assert!((gain - solar_heat * F_PREN_RENHEAT).abs() < 1e-6);
        // A combi system also supplies the space-heating node (9.2.3.4).
        let mut combi = heater;
        combi.solar_use = crate::solar_thermal::SolarUse::Combi;
        system.solar = vec![combi];
        sample.hot_water = Some(system);
        let combi = assess_building_performance(&sample);
        assert_eq!(combi.status, "calculated_unverified", "{:?}", combi.issues);
        let march = &combi.space_heating.monthly[2];
        assert!(march.solar_gain_kwh > 0.0);
        assert!(march.generator_output_kwh < plain.space_heating.monthly[2].generator_output_kwh);
        assert!(
            (march.solar_gain_kwh
                - combi.hot_water.as_ref().unwrap().months[2].solar_space_heating_kwh)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn hot_water_couples_to_annex_v_and_the_booster_cooling_extraction() {
        use crate::annex_w::{
            BoosterClass, BoosterHeatPump, BoosterHeatSource, BoosterSourceCarrier, BoosterTest,
        };
        use crate::domestic_hot_water::HotWaterGenerator;
        let mut sample = input();
        sample.hot_water = Some(hot_water_system(HotWaterGenerator::HeatPump {
            declared: None,
            exhaust_air_source: false,
            source_correction: None,
            measured_class: None,
            outdoor_air_fraction: None,
            same_ground_source: true,
        }));
        let booster = BoosterHeatPump {
            low_test: BoosterTest {
                source_temperature_c: 24.0,
                cop: 3.0,
            },
            high_test: BoosterTest {
                source_temperature_c: 40.0,
                cop: 4.2,
            },
            measured_class: BoosterClass::Class2,
            standing_loss_kw: 0.02,
            source_temperatures_c: vec![30.0],
            cooling_extraction_kwh: None,
            heat_source: BoosterHeatSource::CollectiveGenerator {
                generation_efficiency: 0.9,
                carrier: BoosterSourceCarrier::Gas,
                source_reference: "collective boiler".into(),
            },
            test_report_reference: "synthetic".into(),
        };
        let mut second = hot_water_system(HotWaterGenerator::BoosterHeatPump(Box::new(booster)));
        second.connected_taps = None;
        sample.additional_hot_water_systems = vec![second];
        // Table V.1 c_source goes to the heat pump on the same source.
        let month = crate::space_cooling::CoolingMonth {
            booster_extraction_kwh: 30.0,
            ..Default::default()
        };
        let cooling = CoolingAssessment {
            regeneration_return_kwh: None,
            cooling_limit_c: 15.0,
            internal_temperature_shift_k: 0.0,
            generator_shares: Vec::new(),
            months: vec![month; 12],
            zone_booster_extraction_kwh: Vec::new(),
            interpretations: Vec::new(),
            systems: Vec::new(),
            warnings: Vec::new(),
        };
        let coupled = coupled_hot_water_input(&sample, Some(1.02), Some(&cooling)).unwrap();
        assert!(matches!(
            coupled.hot_water.as_ref().unwrap().generator,
            HotWaterGenerator::HeatPump {
                source_correction: Some(value),
                ..
            } if (value - 1.02).abs() < 1e-12
        ));
        // W.3: Q_C;HP;si;mi of the cooling chain (10.6/10.9) on the booster.
        let HotWaterGenerator::BoosterHeatPump(pump) =
            &coupled.additional_hot_water_systems[0].generator
        else {
            unreachable!()
        };
        assert_eq!(pump.cooling_extraction_kwh, Some(vec![30.0; 12]));
        // Nothing to couple: no change.
        let mut plain = sample.clone();
        plain.additional_hot_water_systems.clear();
        assert!(coupled_hot_water_input(&plain, None, None).is_none());
    }

    #[test]
    fn same_source_hot_water_heat_pump_joins_v1_and_takes_its_c_source() {
        use crate::domestic_hot_water::HotWaterGenerator;
        let mut sample = input();
        let forfait = crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
            installation_year: None,
            installation_year_reference: None,
            generator_id: "hp".into(),
            classification_source_reference: "system design".into(),
            scope: crate::forfait_heat_pump_draft::TableScope::ResidentialAtMost25Kw,
            source: TableSource::Ground,
            sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
            design_supply_temperature_c: Some(35.0),
            source_correction_factor: None,
            source_correction_reference: None,
            collective_groundwater_source_type: None,
            thermal_capacity_kw: Some(8.0),
            capacity_source_reference: Some("rated".into()),
            collective_building_installation: Some(false),
            row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
            high_efficiency_evidence: None,
            source_temperature_c: None,
            source_temperature_evidence_reference: None,
            source_quality_declaration_reference: None,
            quality_declaration: None,
        };
        sample.space_heating.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: Some(crate::annex_v::RegenerationInput {
                free_cooling_from_source: false,
                solar: Vec::new(),
                source_reference: "design".into(),
            }),
            forfait,
            source_system: SourceSystem::Individual,
            source_system_reference: "own borehole".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        sample.hot_water = Some(hot_water_system(HotWaterGenerator::HeatPump {
            declared: None,
            exhaust_air_source: false,
            source_correction: None,
            measured_class: None,
            outdoor_air_fraction: None,
            same_ground_source: true,
        }));
        let context = hot_water_context(&sample);
        // V.1 denominator: the hot water delivered with c_source = 1.
        let water = regeneration_hot_water(&sample, context).unwrap();
        assert!(water.annual_kwh > 0.0);
        assert!(water.generation_efficiency > 0.0, "{water:?}");
        // Without the flag nothing joins V.1.
        let mut plain = sample.clone();
        if let Some(HotWaterSystem {
            generator:
                HotWaterGenerator::HeatPump {
                    same_ground_source, ..
                },
            ..
        }) = plain.hot_water.as_mut()
        {
            *same_ground_source = false;
        }
        assert!(regeneration_hot_water(&plain, context).is_none());
        // The whole run gives the heat pump on the same source a table V.1
        // value (no regeneration here: R < 0,5 → 1,00).
        let mut chain_input = sample.space_heating.clone();
        chain_input.regeneration_hot_water = Some(water);
        let heating = assess_space_heating_chain(&chain_input);
        assert_eq!(
            regeneration_source_correction(&sample, &chain_input, &heating),
            Some(1.0)
        );
    }

    fn hot_water_system(generator: crate::domestic_hot_water::HotWaterGenerator) -> HotWaterSystem {
        use crate::domestic_hot_water::{HotWaterEmission, HotWaterNeed, ServedTaps};
        HotWaterSystem {
            declared_share: None,
            need: HotWaterNeed::Residential {
                dwelling_count: 1,
                source_reference: "one dwelling".into(),
            },
            emission: HotWaterEmission::Residential {
                served: ServedTaps::KitchenAndBathroom,
                kitchen_length_m: Some(1.0),
                kitchen_pipe_diameter: None,
                bathroom_length_m: Some(1.0),
                source_reference: "drawing".into(),
            },
            shower_heat_recovery: None,
            circulation: None,
            storage: Vec::new(),
            delivery_sets: None,
            boiling_water_tap: false,
            generator,
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
            connected_taps: None,
            unheated_reduction_factor: None,
        }
    }

    #[test]
    fn several_hot_water_systems_split_the_need_by_13_19a() {
        use crate::domestic_hot_water::{
            residential_need_fractions, ConnectedTaps, GasAppliance, HotWaterEmission,
            HotWaterGenerator, ServedTaps,
        };
        // 13.19a: one bathroom on the combi, one kitchen on the geyser.
        let fractions = residential_need_fractions(&[
            Some(ConnectedTaps {
                bathrooms: 1,
                kitchens: 0,
            }),
            Some(ConnectedTaps {
                bathrooms: 0,
                kitchens: 1,
            }),
        ])
        .unwrap();
        assert!((fractions[0] - 0.8).abs() < 1e-12);
        assert!((fractions[1] - 0.2).abs() < 1e-12);
        // Two bathrooms over two systems, one kitchen on the first.
        let fractions = residential_need_fractions(&[
            Some(ConnectedTaps {
                bathrooms: 1,
                kitchens: 1,
            }),
            Some(ConnectedTaps {
                bathrooms: 1,
                kitchens: 0,
            }),
        ])
        .unwrap();
        assert!((fractions[0] - 0.6).abs() < 1e-12);
        assert!((fractions[1] - 0.4).abs() < 1e-12);
        assert!(residential_need_fractions(&[None, None]).is_none());

        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let combi = hot_water_system(HotWaterGenerator::GasAppliance {
            appliance: GasAppliance::CombiGaskeurHrCw,
            measured_class: Some(crate::domestic_hot_water::ApplicationClass::Class1),
            kitchen_only: false,
            declared: None,
            annex_t: None,
            annex_t_conditions: None,
        });
        sample.hot_water = Some(combi.clone());
        let single = assess_building_performance(&sample);
        assert_eq!(
            single.status, "calculated_unverified",
            "{:?}",
            single.issues
        );
        let total_need = single.hot_water.as_ref().unwrap().annual_net_need_kwh;

        let mut bathroom = combi;
        bathroom.emission = HotWaterEmission::Residential {
            served: ServedTaps::BathroomOnly,
            kitchen_length_m: None,
            kitchen_pipe_diameter: None,
            bathroom_length_m: Some(1.0),
            source_reference: "drawing".into(),
        };
        let mut kitchen = hot_water_system(HotWaterGenerator::GasAppliance {
            appliance: GasAppliance::KitchenGeyser,
            measured_class: None,
            kitchen_only: true,
            declared: None,
            annex_t: None,
            annex_t_conditions: None,
        });
        kitchen.emission = HotWaterEmission::Residential {
            served: ServedTaps::KitchenOnly,
            kitchen_length_m: Some(1.0),
            kitchen_pipe_diameter: None,
            bathroom_length_m: None,
            source_reference: "drawing".into(),
        };
        sample.hot_water = Some(bathroom.clone());
        sample.additional_hot_water_systems = vec![kitchen.clone()];
        // 13.19a needs the connected taps of every system.
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "hot_water_connected_taps_required"));
        bathroom.connected_taps = Some(ConnectedTaps {
            bathrooms: 1,
            kitchens: 0,
        });
        kitchen.connected_taps = Some(ConnectedTaps {
            bathrooms: 0,
            kitchens: 1,
        });
        sample.hot_water = Some(bathroom);
        sample.additional_hot_water_systems = vec![kitchen];
        let split = assess_building_performance(&sample);
        assert_eq!(split.status, "calculated_unverified", "{:?}", split.issues);
        let merged = split.hot_water.as_ref().unwrap();
        // The systems together deliver the building's net need once.
        assert!((merged.annual_net_need_kwh - total_need).abs() < 1e-6);
        // The kitchen geyser's lower efficiency raises the gas use.
        let gas = |result: &BuildingPerformanceAssessment| -> f64 {
            result
                .carriers
                .iter()
                .filter(|row| row.carrier == "gas")
                .map(|row| row.used_kwh)
                .sum()
        };
        assert!(gas(&split) > gas(&single));
    }

    #[test]
    fn solar_space_heating_only_feeds_the_node_and_no_hot_water() {
        use crate::domestic_hot_water::{GasAppliance, HotWaterGenerator};
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let mut system = hot_water_system(HotWaterGenerator::GasAppliance {
            appliance: GasAppliance::CombiGaskeurHrCw,
            measured_class: Some(crate::domestic_hot_water::ApplicationClass::Class1),
            kitchen_only: false,
            declared: None,
            annex_t: None,
            annex_t_conditions: None,
        });
        sample.hot_water = Some(system.clone());
        let plain = assess_building_performance(&sample);
        system.solar = vec![serde_json::from_value(serde_json::json!({
            "id": "roof", "solarUse": "space_heating",
            "method": {"method": "calculated", "solarType": "preheater",
                "collectors": {"moduleAreaM2": 2.0, "moduleCount": 2, "orientation": "south",
                    "tiltDeg": 45.0, "obstruction": {"method": "minimal"},
                    "efficiency": {"method": "forfait", "collector": "glazed"},
                    "loopPipes": {"method": "forfait"}},
                "storage": {"totalVolumeL": 200.0, "loss": {"method": "label", "label": "b"}}},
            "sourceReference": "datasheet"
        }))
        .unwrap()];
        sample.hot_water = Some(system);
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let hot_water = result.hot_water.as_ref().unwrap();
        // SOL_USE = SHS: f_W;use = 0, f_H;use = 1 (13.85).
        assert_eq!(hot_water.annual_solar_renewable_kwh, 0.0);
        let march = &result.space_heating.monthly[2];
        assert!(march.solar_gain_kwh > 0.0);
        assert!(march.generator_output_kwh < plain.space_heating.monthly[2].generator_output_kwh);
    }

    #[test]
    fn standalone_space_heating_solar_feeds_the_node_without_a_hot_water_system() {
        let mut sample = input();
        let plain = assess_building_performance(&sample);
        let heater: crate::solar_thermal::SolarWaterHeater =
            serde_json::from_value(serde_json::json!({
                "id": "roof", "solarUse": "space_heating",
                "method": {"method": "calculated", "solarType": "preheater",
                    "collectors": {"moduleAreaM2": 2.0, "moduleCount": 2, "orientation": "south",
                        "tiltDeg": 45.0, "obstruction": {"method": "minimal"},
                        "efficiency": {"method": "forfait", "collector": "glazed"},
                        "loopPipes": {"method": "forfait"}},
                    "storage": {"totalVolumeL": 200.0, "loss": {"method": "label", "label": "b"}}},
                "sourceReference": "datasheet"
            }))
            .unwrap();
        assert!(sample.hot_water.is_none());
        sample.space_heating_solar = vec![heater.clone()];
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let solar = result.standalone_solar.as_ref().unwrap();
        let march = &result.space_heating.monthly[2];
        assert!(solar.space_heating_kwh[2] > 0.0);
        // 9.2.3.4: MIN(node, solar) reaches the node.
        assert!(march.solar_gain_kwh > 0.0);
        assert!(march.solar_gain_kwh <= solar.space_heating_kwh[2] + 1e-9);
        assert!(march.generator_output_kwh < plain.space_heating.monthly[2].generator_output_kwh);
        // 13.67: the pump energy is electricity.
        assert!(solar.auxiliary_kwh.iter().sum::<f64>() > 0.0);
        // 13.68: Q_H;sol;ls;rbl joins Q_H;ls;rbl (7.3) and lowers the need.
        assert!(solar.recoverable_kwh[0] > 0.0);
        assert!(
            result.space_heating.monthly[0].heating_need_kwh
                < plain.space_heating.monthly[0].heating_need_kwh
        );
        // Only space-heating systems may stand alone.
        let mut water = heater;
        water.solar_use = crate::solar_thermal::SolarUse::WaterHeating;
        sample.space_heating_solar = vec![water];
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "solar_standalone_space_heating_only"));
    }

    #[test]
    fn hot_water_from_the_heating_system_is_split_per_13_184() {
        use crate::domestic_hot_water::HotWaterGenerator;
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        sample.hot_water = Some(hot_water_system(HotWaterGenerator::HeatingSystem));
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let jan = &result.space_heating.monthly[0];
        let split = &result.hot_water_from_heating[0];
        let share = jan.hot_water_load_kwh / jan.generator_output_kwh;
        assert!((split.share - share).abs() < 1e-12);
        assert!((split.natural_gas_kwh - share * jan.natural_gas_kwh).abs() < 1e-9);
        // Without a hot-water load on the node there is nothing to split.
        sample.hot_water = Some(hot_water_system(HotWaterGenerator::ElectricInstantaneous));
        assert!(assess_building_performance(&sample)
            .hot_water_from_heating
            .is_empty());
    }

    #[test]
    fn combi_hot_water_is_e_w_without_bacs_in_a_utility_building() {
        use crate::domestic_hot_water::{
            HotWaterEmission, HotWaterGenerator, HotWaterNeed, UtilityArea,
        };
        use crate::monthly_demand::{LightingRecovery, UsageFunction};
        let mut sample = input();
        sample.calculation_scope = CalculationScope::Utility;
        sample.label_function = Some(LabelFunction::Office);
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let demand = &mut sample.space_heating.demand;
        demand.usage_function = UsageFunction::Office;
        demand.dwelling_type = None;
        demand.setpoints.heating_c = 21.0;
        demand.internal_gains = InternalGains::Utility {
            lighting: UtilityLighting::Declared {
                annual_kwh: 0.0,
                recovery: LightingRecovery::Other,
            },
            hot_water_recoverable_kwh: Vec::new(),
            source_reference: "tables 7.2/7.3".into(),
        };
        let area = demand.usable_floor_area_m2;
        let mut system = hot_water_system(HotWaterGenerator::HeatingSystem);
        system.need = HotWaterNeed::Utility {
            areas: vec![UtilityArea {
                function: LabelFunction::Office,
                area_m2: area,
            }],
            source_reference: "plan".into(),
        };
        system.emission = HotWaterEmission::Utility {
            mean_length_m: 2.0,
            source_reference: "plan".into(),
        };
        sample.hot_water = Some(system);
        sample.bacs_factor = 1.0;
        let plain = assess_building_performance(&sample);
        assert_eq!(plain.status, "calculated_unverified", "{:?}", plain.issues);
        sample.bacs_factor = 1.05;
        let weighted = assess_building_performance(&sample);
        assert_eq!(
            weighted.status, "calculated_unverified",
            "{:?}",
            weighted.issues
        );
        assert_services_reconcile(&weighted);
        // 13.184/13.185 (p. 653) with 5.20a (p. 89): only the space-heating
        // part of the generator gas carries f_BACS; the combi share is E_W.
        let mut space_gas = 0.0;
        let mut combi_gas = 0.0;
        for (row, split) in weighted
            .space_heating
            .monthly
            .iter()
            .zip(&weighted.hot_water_from_heating)
        {
            combi_gas += split.natural_gas_kwh;
            space_gas += row.natural_gas_kwh - split.natural_gas_kwh;
        }
        assert!(combi_gas > 0.0);
        let gas = |result: &BuildingPerformanceAssessment| -> f64 {
            result
                .carriers
                .iter()
                .filter(|row| row.carrier == "gas")
                .map(|row| row.used_kwh)
                .sum()
        };
        let delta = gas(&weighted) - gas(&plain);
        assert!((delta - 0.05 * space_gas).abs() < 1e-6, "{delta}");
        let service_gas = |service: &str| -> f64 {
            weighted
                .energy_by_service
                .annual
                .iter()
                .filter(|row| row.service == service && row.carrier == "gas")
                .map(|row| row.used_kwh)
                .sum()
        };
        assert!((service_gas("hotWater") - combi_gas).abs() < 1e-6);
        assert!((service_gas("heating") - 1.05 * space_gas).abs() < 1e-6);
    }

    #[test]
    fn combi_share_is_per_system_with_an_additional_boiler() {
        use crate::domestic_hot_water::{
            HotWaterEmission, HotWaterGenerator, HotWaterNeed, UtilityArea,
        };
        use crate::monthly_demand::{LightingRecovery, UsageFunction};
        // 13.184 (p. 653) and 9.1 (p. 288) split per system: a heat pump
        // with the hot-water load plus an additional gas boiler for zone 2.
        let mut sample = input();
        sample.calculation_scope = CalculationScope::Utility;
        sample.label_function = Some(LabelFunction::Office);
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let demand = &mut sample.space_heating.demand;
        demand.usage_function = UsageFunction::Office;
        demand.dwelling_type = None;
        demand.setpoints.heating_c = 21.0;
        demand.internal_gains = InternalGains::Utility {
            lighting: UtilityLighting::Declared {
                annual_kwh: 0.0,
                recovery: LightingRecovery::Other,
            },
            hot_water_recoverable_kwh: Vec::new(),
            source_reference: "tables 7.2/7.3".into(),
        };
        let area = demand.usable_floor_area_m2;
        let boiler_system = sample.space_heating.clone();
        sample.space_heating.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: None,
            forfait: crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
                installation_year: None,
                installation_year_reference: None,
                generator_id: "hp".into(),
                classification_source_reference: "system design".into(),
                scope: crate::forfait_heat_pump_draft::TableScope::UtilityCollectiveOrOver25Kw,
                source: TableSource::OutdoorAir,
                sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
                design_supply_temperature_c: Some(35.0),
                source_correction_factor: None,
                source_correction_reference: None,
                collective_groundwater_source_type: None,
                thermal_capacity_kw: Some(30.0),
                capacity_source_reference: Some("rated".into()),
                collective_building_installation: Some(false),
                row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
                high_efficiency_evidence: None,
                source_temperature_c: None,
                source_temperature_evidence_reference: None,
                source_quality_declaration_reference: None,
                quality_declaration: None,
            },
            source_system: SourceSystem::Individual,
            source_system_reference: "own unit".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        let mut second = boiler_system.demand.clone();
        second.zone_id = "z2".into();
        let mut boiler = boiler_system;
        boiler.demand = second;
        boiler.additional_zones.clear();
        sample.additional_heating_systems.push(boiler);
        sample.total_usable_floor_area_m2 *= 2.0;
        let mut system = hot_water_system(HotWaterGenerator::HeatingSystem);
        system.need = HotWaterNeed::Utility {
            areas: vec![UtilityArea {
                function: LabelFunction::Office,
                area_m2: area,
            }],
            source_reference: "plan".into(),
        };
        system.emission = HotWaterEmission::Utility {
            mean_length_m: 2.0,
            source_reference: "plan".into(),
        };
        sample.hot_water = Some(system);
        sample.heat_pump_renewable = Some(HeatPumpRenewableEvidence {
            source_below_20_c: true,
            exhaust_air_source: false,
            source_reference: "unit".into(),
            combined_outdoor_and_exhaust_air: false,
            outdoor_air_heat_fraction: None,
            outdoor_air_fraction_reference: None,
        });
        sample.bacs_factor = 1.05;
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        assert_services_reconcile(&result);
        let service = |name: &str, carrier: &str| -> f64 {
            result
                .energy_by_service
                .annual
                .iter()
                .filter(|row| row.service == name && row.carrier == carrier)
                .map(|row| row.used_kwh)
                .sum()
        };
        // Only the boiler burns gas: all of it is E_H × f_BACS.
        let boiler_gas: f64 = result
            .space_heating
            .monthly
            .iter()
            .map(|row| row.natural_gas_kwh)
            .sum();
        assert!(boiler_gas > 0.0);
        assert!(result
            .hot_water_from_heating
            .iter()
            .all(|split| split.natural_gas_kwh == 0.0));
        assert!(service("hotWater", "gas").abs() < 1e-9);
        assert!((service("heating", "gas") - 1.05 * boiler_gas).abs() < 1e-6);
        // The heat pump's hot-water share of its own electricity is E_W.
        let combi_el: f64 = result
            .hot_water_from_heating
            .iter()
            .map(|split| split.electricity_kwh)
            .sum();
        assert!(combi_el > 0.0);
        assert!(service("hotWater", "el") >= combi_el - 1e-9);
        // The share is relative to the heat pump's own output, so it is
        // larger than the share of the combined output of both systems.
        let jan = &result.space_heating.monthly[0];
        let combined_share = jan.hot_water_load_kwh / jan.generator_output_kwh;
        assert!(result.hot_water_from_heating[0].share > combined_share);
    }

    #[test]
    fn heating_system_hot_water_loads_the_space_heating_node() {
        use crate::domestic_hot_water::HotWaterGenerator;
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        sample.hot_water = Some(hot_water_system(HotWaterGenerator::ElectricInstantaneous));
        let plain = assess_building_performance(&sample);
        assert_eq!(plain.status, "calculated_unverified", "{:?}", plain.issues);
        sample.hot_water = Some(hot_water_system(HotWaterGenerator::HeatingSystem));
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let hot_water = result.hot_water.as_ref().unwrap();
        let jan = &result.space_heating.monthly[0];
        let load = hot_water.months[0].heating_system_load_kwh;
        assert!(load > 0.0);
        // 13.185: the node supplies E_W;gen;in;conv;hj; hot water itself has
        // no carrier.
        assert!((jan.hot_water_load_kwh - load).abs() < 1e-9);
        assert_eq!(hot_water.months[0].carrier_input_kwh, 0.0);
        let extra = jan.generator_output_kwh - plain.space_heating.monthly[0].generator_output_kwh;
        // The electric instantaneous heater adds recoverable losses (13.179)
        // to the plain run, so the difference is at least the load.
        assert!(extra >= load - 1e-6);
    }

    #[test]
    fn exhaust_air_hot_water_heat_pump_feeds_13_148_and_13_149_into_chapter_11() {
        use crate::domestic_hot_water::{ExhaustAirUse, HotWaterGenerator};
        use crate::forfait_heat_pump_draft::TableSource;
        let mut sample = input();
        sample.declared_uses.retain(|item| {
            !matches!(
                item.service,
                Service::DomesticHotWater | Service::VentilationFans
            )
        });
        let demand = &mut sample.space_heating.demand;
        let ventilation: crate::ventilation::VentilationInput =
            serde_json::from_value(serde_json::json!({
                "zoneId": demand.zone_id,
                "usableFloorAreaM2": demand.usable_floor_area_m2,
                "category": "residential",
                "functions": [{"function": "residential", "areaM2": demand.usable_floor_area_m2}],
                "dwellingCount": 1,
                "buildingHeightM": 9.0,
                "constructionYear": 2020,
                "heatingSetpointC": demand.setpoints.heating_c,
                "coolingSetpointC": demand.setpoints.cooling_c,
                "system": {"kind": "single", "unit": {"variant": "c1", "ducts": "luka_a_b_c", "equipmentReference": "synthetic"}},
                "infiltration": {"method": "measured", "qv10DmPerSM2": 0.4, "sourceReference": "synthetic"},
                "fans": {"method": "forfait", "current": "dc", "manufactureYear": 2020},
                "sourceReference": "synthetic"
            }))
            .unwrap();
        demand.ventilation_flows.clear();
        demand.ventilation = Some(ventilation.clone());
        let area = demand.usable_floor_area_m2;
        for generator in [
            HotWaterGenerator::HeatPump {
                declared: None,
                same_ground_source: false,
                exhaust_air_source: true,
                source_correction: None,
                measured_class: None,
                outdoor_air_fraction: None,
            },
            HotWaterGenerator::HeatPumpSeries {
                heat_pump_count: Some(2),
                last_source: TableSource::ExhaustAir,
                last_source_temperature_c: None,
                last_source_temperature_evidence_reference: None,
            },
        ] {
            let mut system = hot_water_system(generator);
            system.exhaust_air = Some(ExhaustAirUse {
                ventilation_suitable: true,
                heating_time_fraction: Vec::new(),
                declared_flow_m3_per_h: None,
            });
            sample.hot_water = Some(system);
            let result = assess_building_performance(&sample);
            assert_eq!(
                result.status, "calculated_unverified",
                "{:?}",
                result.issues
            );
            let hot_water = result.hot_water.as_ref().unwrap();
            let f_w = hot_water.exhaust_air.as_ref().unwrap().time_fraction[0];
            assert!(f_w > 0.0 && f_w < 1.0);
            // 13.148 forfait (one zone): MAX(MAX(44; 0,44·A)·3,6; q_ODA;req).
            let base = crate::ventilation::calculate_ventilation(&ventilation)
                .unwrap()
                .months[0]
                .heating
                .required_outdoor_air_m3_per_h;
            let q_w = ((44.0_f64).max(0.44 * area) * 3.6).max(base);
            assert!(q_w < 250.0, "declared flow must differ from forfait flow");
            // 11.23: (1 − f_H − f_W)·q + f_W·q_W with f_H = 0.
            let expected = (1.0 - f_w) * base + f_w * q_w;
            let actual = result
                .space_heating
                .demand
                .ventilation
                .as_ref()
                .unwrap()
                .months[0]
                .heating
                .required_outdoor_air_m3_per_h;
            assert!((actual - expected).abs() < 1e-9, "{actual} vs {expected}");

            // 13.148a: a declared minimum flow replaces the forfait value.
            sample
                .hot_water
                .as_mut()
                .unwrap()
                .exhaust_air
                .as_mut()
                .unwrap()
                .declared_flow_m3_per_h = Some(250.0);
            let declared = assess_building_performance(&sample);
            assert_eq!(
                declared.status, "calculated_unverified",
                "{:?}",
                declared.issues
            );
            let declared_f_w = declared
                .hot_water
                .as_ref()
                .unwrap()
                .exhaust_air
                .as_ref()
                .unwrap()
                .time_fraction[0];
            let declared_actual = declared
                .space_heating
                .demand
                .ventilation
                .as_ref()
                .unwrap()
                .months[0]
                .heating
                .required_outdoor_air_m3_per_h;
            let declared_expected =
                (1.0 - declared_f_w) * base + declared_f_w * 250.0_f64.max(base);
            assert!(
                (declared_actual - declared_expected).abs() < 1e-9,
                "{declared_actual} vs {declared_expected}"
            );
        }
    }

    #[test]
    fn separate_exhaust_air_hot_water_systems_need_distinct_flow_model() {
        use crate::domestic_hot_water::{ConnectedTaps, ExhaustAirUse, HotWaterGenerator};
        use crate::forfait_heat_pump_draft::TableSource;
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let mut bathroom = hot_water_system(HotWaterGenerator::HeatPump {
            declared: None,
            same_ground_source: false,
            exhaust_air_source: true,
            source_correction: None,
            measured_class: None,
            outdoor_air_fraction: None,
        });
        bathroom.connected_taps = Some(ConnectedTaps {
            bathrooms: 1,
            kitchens: 0,
        });
        bathroom.exhaust_air = Some(ExhaustAirUse {
            ventilation_suitable: true,
            heating_time_fraction: Vec::new(),
            declared_flow_m3_per_h: None,
        });
        let mut kitchen = hot_water_system(HotWaterGenerator::HeatPumpSeries {
            heat_pump_count: Some(2),
            last_source: TableSource::ExhaustAir,
            last_source_temperature_c: None,
            last_source_temperature_evidence_reference: None,
        });
        kitchen.connected_taps = Some(ConnectedTaps {
            bathrooms: 0,
            kitchens: 1,
        });
        kitchen.exhaust_air = bathroom.exhaust_air.clone();
        sample.hot_water = Some(bathroom);
        sample.additional_hot_water_systems = vec![kitchen];
        let result = assess_building_performance(&sample);
        assert!(result.issues.iter().any(|issue| {
            issue.code == "hot_water_multiple_exhaust_air_pumps_unsupported"
                && issue.path == "additionalHotWaterSystems"
        }));
        assert!(result.annual_primary_fossil_kwh.is_none());
    }

    #[test]
    fn one_exhaust_air_pump_with_separate_electric_kitchen_system_is_calculated() {
        use crate::domestic_hot_water::{
            ConnectedTaps, ExhaustAirUse, HotWaterEmission, HotWaterGenerator, ServedTaps,
        };
        let mut sample = input();
        sample.declared_uses.retain(|item| {
            !matches!(
                item.service,
                Service::DomesticHotWater | Service::VentilationFans
            )
        });
        let demand = &mut sample.space_heating.demand;
        demand.ventilation_flows.clear();
        demand.ventilation = Some(
            serde_json::from_value(serde_json::json!({
                "zoneId": demand.zone_id,
                "usableFloorAreaM2": demand.usable_floor_area_m2,
                "category": "residential",
                "functions": [{"function": "residential", "areaM2": demand.usable_floor_area_m2}],
                "dwellingCount": 1,
                "buildingHeightM": 9.0,
                "constructionYear": 2020,
                "heatingSetpointC": demand.setpoints.heating_c,
                "coolingSetpointC": demand.setpoints.cooling_c,
                "system": {"kind": "single", "unit": {"variant": "c1", "ducts": "luka_a_b_c", "equipmentReference": "synthetic"}},
                "infiltration": {"method": "measured", "qv10DmPerSM2": 0.4, "sourceReference": "synthetic"},
                "fans": {"method": "forfait", "current": "dc", "manufactureYear": 2020},
                "sourceReference": "synthetic"
            }))
            .unwrap(),
        );
        let mut bathroom = hot_water_system(HotWaterGenerator::HeatPump {
            declared: None,
            same_ground_source: false,
            exhaust_air_source: true,
            source_correction: None,
            measured_class: None,
            outdoor_air_fraction: None,
        });
        bathroom.connected_taps = Some(ConnectedTaps {
            bathrooms: 1,
            kitchens: 0,
        });
        bathroom.emission = HotWaterEmission::Residential {
            served: ServedTaps::BathroomOnly,
            kitchen_length_m: None,
            kitchen_pipe_diameter: None,
            bathroom_length_m: Some(1.0),
            source_reference: "drawing".into(),
        };
        bathroom.exhaust_air = Some(ExhaustAirUse {
            ventilation_suitable: true,
            heating_time_fraction: Vec::new(),
            declared_flow_m3_per_h: None,
        });
        let mut kitchen = hot_water_system(HotWaterGenerator::ElectricInstantaneous);
        kitchen.connected_taps = Some(ConnectedTaps {
            bathrooms: 0,
            kitchens: 1,
        });
        kitchen.emission = HotWaterEmission::Residential {
            served: ServedTaps::KitchenOnly,
            kitchen_length_m: Some(1.0),
            kitchen_pipe_diameter: None,
            bathroom_length_m: None,
            source_reference: "drawing".into(),
        };
        sample.hot_water = Some(bathroom);
        sample.additional_hot_water_systems = vec![kitchen];
        let base_flow = crate::ventilation::calculate_ventilation(
            sample.space_heating.demand.ventilation.as_ref().unwrap(),
        )
        .unwrap()
        .months[0]
            .heating
            .required_outdoor_air_m3_per_h;
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        assert!(result.annual_primary_fossil_kwh.is_some());
        let fraction = result
            .hot_water
            .as_ref()
            .unwrap()
            .exhaust_air
            .as_ref()
            .unwrap()
            .time_fraction[0];
        assert!(fraction > 0.0 && fraction < 1.0);
        let hot_water_flow =
            (44.0_f64.max(0.44 * sample.total_usable_floor_area_m2) * 3.6).max(base_flow);
        let actual_flow = result
            .space_heating
            .demand
            .ventilation
            .as_ref()
            .unwrap()
            .months[0]
            .heating
            .required_outdoor_air_m3_per_h;
        let expected_flow = (1.0 - fraction) * base_flow + fraction * hot_water_flow;
        assert!((actual_flow - expected_flow).abs() < 1e-9);

        // The return-air source can also be the additional system. Merging
        // must retain its ventilation coupling regardless of system order.
        let mut reversed = sample.clone();
        std::mem::swap(
            reversed.hot_water.as_mut().unwrap(),
            &mut reversed.additional_hot_water_systems[0],
        );
        let reversed_result = assess_building_performance(&reversed);
        assert_eq!(
            reversed_result.status, "calculated_unverified",
            "{:?}",
            reversed_result.issues
        );
        assert!(
            (reversed_result.annual_primary_fossil_kwh.unwrap()
                - result.annual_primary_fossil_kwh.unwrap())
            .abs()
                < 1e-9
        );
        let reversed_flow = reversed_result
            .space_heating
            .demand
            .ventilation
            .as_ref()
            .unwrap()
            .months[0]
            .heating
            .required_outdoor_air_m3_per_h;
        assert!((reversed_flow - actual_flow).abs() < 1e-9);
    }

    #[test]
    fn combi_exhaust_air_heat_pump_creates_the_overventilation_block() {
        use crate::domestic_hot_water::{ExhaustAirUse, HotWaterGenerator};
        let mut sample = input();
        sample.declared_uses.retain(|item| {
            !matches!(
                item.service,
                Service::DomesticHotWater | Service::VentilationFans
            )
        });
        let demand = &mut sample.space_heating.demand;
        let ventilation: crate::ventilation::VentilationInput =
            serde_json::from_value(serde_json::json!({
                "zoneId": demand.zone_id,
                "usableFloorAreaM2": demand.usable_floor_area_m2,
                "category": "residential",
                "functions": [{"function": "residential", "areaM2": demand.usable_floor_area_m2}],
                "dwellingCount": 1,
                "buildingHeightM": 9.0,
                "constructionYear": 2020,
                "heatingSetpointC": demand.setpoints.heating_c,
                "coolingSetpointC": demand.setpoints.cooling_c,
                "system": {"kind": "single", "unit": {"variant": "c1", "ducts": "luka_a_b_c", "equipmentReference": "synthetic"}},
                "infiltration": {"method": "measured", "qv10DmPerSM2": 0.4, "sourceReference": "synthetic"},
                "fans": {"method": "forfait", "current": "dc", "manufactureYear": 2020},
                "sourceReference": "synthetic"
            }))
            .unwrap();
        demand.ventilation_flows.clear();
        demand.ventilation = Some(ventilation);
        let mut system = hot_water_system(HotWaterGenerator::HeatPump {
            declared: None,
            same_ground_source: false,
            exhaust_air_source: true,
            source_correction: None,
            measured_class: None,
            outdoor_air_fraction: None,
        });
        // A combi heat pump (f_combi = 1 in October–March).
        let mut combi = vec![0.0; 12];
        for month in [0, 1, 2, 9, 10, 11] {
            combi[month] = 1.0;
        }
        system.exhaust_air = Some(ExhaustAirUse {
            ventilation_suitable: true,
            heating_time_fraction: combi,
            declared_flow_m3_per_h: Some(250.0),
        });
        sample.hot_water = Some(system);
        let mut chain = sample.space_heating.clone();
        let context = hot_water_context(&sample);
        let result = crate::domestic_hot_water::assess_hot_water(
            sample.hot_water.as_ref().unwrap(),
            context,
        )
        .unwrap();
        let exhaust = result.exhaust_air.as_ref().unwrap();
        assert!(!exhaust.hot_water_only);
        apply_exhaust_air_hot_water(&result, chain.demand.usable_floor_area_m2, &mut chain);
        let over = chain
            .demand
            .ventilation
            .as_ref()
            .unwrap()
            .overventilation
            .as_ref()
            .expect("created for the combi heat pump");
        assert_eq!(over.hot_water_time_fraction, exhaust.time_fraction);
        assert_eq!(over.heating_time_fraction, vec![0.0; 12]);
        // 13.148a with the declared flow.
        assert!(over
            .hot_water_flow_m3_per_h
            .iter()
            .all(|q| *q >= 250.0 - 1e-9));
        let full = assess_building_performance(&sample);
        assert_eq!(full.status, "calculated_unverified", "{:?}", full.issues);
    }

    #[test]
    fn hot_water_losses_use_the_levelled_setpoint() {
        use crate::domestic_hot_water::{
            Circulation, CirculationPump, HotWaterGenerator, PipeInsulation, PumpControl,
        };
        let mut sample = input();
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let mut system = hot_water_system(HotWaterGenerator::ElectricInstantaneous);
        system.circulation = Some(Circulation {
            length_m: Some(20.0),
            unheated_length_m: Some(0.0),
            outer_diameter_mm: Some(22.0),
            insulation: PipeInsulation::None,
            fittings_insulated: false,
            declared_psi_w_per_mk: Some(0.3),
            calculated_psi: None,
            connected_dwellings: Some(1),
            floor_count: 1,
            sport_hall_area_m2: 0.0,
            unheated_ambient_c: None,
            pump: CirculationPump {
                control: PumpControl::UncontrolledOrUnknown,
                label_power_kw: None,
                energy_efficiency_index: None,
            },
            source_reference: "drawing".into(),
        });
        sample.hot_water = Some(system.clone());
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        // 13.26 with ϑ_W;amb = ϑ_int;set;H;zi,mi of 7.9.4 (levelled).
        let levelled = result.space_heating.demand.monthly[0].heating.setpoint_c;
        let loss = result.hot_water.as_ref().unwrap().months[0].circulation_loss_kwh;
        let equivalent = 20.0 + 0.15 / 0.3 * 20.0;
        let expected = 744.0 / 1000.0 * 0.3 * (62.5 - levelled) * equivalent;
        assert!((loss - expected).abs() < 1e-9, "{loss} vs {expected}");
    }

    #[test]
    fn recoverable_hot_water_losses_feed_utility_internal_gains() {
        use crate::domestic_hot_water::{
            HotWaterEmission, HotWaterGenerator, HotWaterNeed, StorageLabel, StorageLoss,
            StorageVessel, UtilityArea,
        };
        use crate::monthly_demand::{LightingRecovery, UsageFunction};
        let mut sample = input();
        sample.calculation_scope = CalculationScope::Utility;
        sample.label_function = Some(LabelFunction::Office);
        sample
            .declared_uses
            .retain(|item| item.service != Service::DomesticHotWater);
        let demand = &mut sample.space_heating.demand;
        demand.usage_function = UsageFunction::Office;
        demand.dwelling_type = None;
        demand.setpoints.heating_c = 21.0;
        demand.internal_gains = InternalGains::Utility {
            lighting: UtilityLighting::Declared {
                annual_kwh: 0.0,
                recovery: LightingRecovery::Other,
            },
            hot_water_recoverable_kwh: Vec::new(),
            source_reference: "tables 7.2/7.3".into(),
        };
        let area = demand.usable_floor_area_m2;
        sample.hot_water = Some(HotWaterSystem {
            declared_share: None,
            need: HotWaterNeed::Utility {
                areas: vec![UtilityArea {
                    function: LabelFunction::Office,
                    area_m2: area,
                }],
                source_reference: "plan".into(),
            },
            emission: HotWaterEmission::Utility {
                mean_length_m: 2.0,
                source_reference: "plan".into(),
            },
            shower_heat_recovery: None,
            circulation: None,
            storage: vec![StorageVessel {
                id: "boiler".into(),
                volume_l: 80.0,
                loss: StorageLoss::Label {
                    label: StorageLabel::C,
                },
                connection_factor: 1,
                electric_boiler_insulated_pipe: false,
                in_heated_zone: true,
                unheated_ambient_c: None,
                not_in_appliance_test: false,
                source_reference: "label".into(),
            }],
            delivery_sets: None,
            boiling_water_tap: false,
            generator: HotWaterGenerator::ElectricBoiler,
            nominal_power_kw: None,
            exhaust_air: None,
            additional_generators: Vec::new(),
            series: None,
            solar: Vec::new(),
            collective: None,
            equipment_reference: "plate".into(),
            connected_taps: None,
            unheated_reduction_factor: None,
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        // 13.63 with table 13.9 label C: S_sto = 14,33 + 7,13·80^0,4 W.
        let storage = (14.33 + 7.13 * 80f64.powf(0.4)) * 744.0 / 1000.0;
        // 7.25–7.29 for an office: 5·0,30 + 4 W/m².
        let expected = 5.5 * area * 744.0 / 1000.0 + storage;
        let january = result.space_heating.demand.monthly[0].internal_gains_kwh;
        assert!((january - expected).abs() < 1e-9, "{january} vs {expected}");
    }

    #[test]
    fn bbl_check_uses_loss_area_ratio_and_available_indicators() {
        let mut sample = input();
        sample.bbl_function = Some(BblFunction::OtherResidential);
        sample.loss_area_m2 = Some(200.0);
        sample.loss_area_source_reference = Some("envelope inventory".into());
        let result = assess_building_performance(&sample);
        let check = result.bbl_check.as_ref().unwrap();
        assert!((check.loss_area_ratio - 2.0).abs() < 1e-12);
        // Synthetic mass class very heavy/light with open ceiling: D_m 180,
        // so paragraph 4 adds 5 kWh/m².
        assert!((check.limits.energy_need_max_kwh_per_m2 - 75.0).abs() < 1e-12);
        assert_eq!(check.energy_need_meets, None);
        assert_eq!(
            check.primary_fossil_meets,
            Some(result.primary_fossil_indicator_kwh_per_m2_year.unwrap() <= 30.0)
        );
        sample.loss_area_source_reference = None;
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "source_reference_required"));
    }

    #[test]
    fn tojuli_needs_component_transmission() {
        let result = assess_building_performance(&input());
        let tojuli = &result.tojuli[0];
        assert_eq!(tojuli.status, "invalid");
        assert!(result.tojuli_max_k.is_none());
        assert_eq!(tojuli.issues[0].code, "tojuli_components_required");
    }

    #[test]
    fn external_heat_uses_forfait_primary_factor() {
        use crate::space_heating_chain::ExternalHeatGenerator;
        let mut sample = input();
        let base = assess_building_performance(&sample);
        sample.space_heating.generator = Generator::ExternalHeat(ExternalHeatGenerator {
            supplier_reference: "contract".into(),
            quality_declaration_present: false,
            auxiliary: Some(crate::space_heating_chain::OtherGeneratorAuxiliary {
                electrically_connected_devices: 1,
                nominal_power_kw: None,
                source_reference: "delivery set".into(),
            }),
        });
        sample.space_heating.distribution_system = Some(none_on_site_system());
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let heat: f64 = result.space_heating.annual_district_heat_kwh.unwrap();
        let base_gas = base.space_heating.annual_natural_gas_kwh.unwrap();
        let base_aux = base.space_heating.annual_auxiliary_electricity_kwh.unwrap();
        let aux = result
            .space_heating
            .annual_auxiliary_electricity_kwh
            .unwrap();
        let expected = base.annual_primary_fossil_kwh.unwrap() - base_gas - base_aux * 1.45
            + heat * 0.9
            + aux * 1.45;
        assert!((result.annual_primary_fossil_kwh.unwrap() - expected).abs() < 1e-6);
        assert!(result.carriers.iter().any(|item| item.carrier == "dh"));
        assert_services_reconcile(&result);
        assert_eq!(
            result.annual_renewable_primary_kwh,
            base.annual_renewable_primary_kwh
        );
    }

    #[test]
    fn a0_check_only_with_permit_date_and_fails_with_gas() {
        let mut sample = input();
        sample.bbl_function = Some(BblFunction::OtherResidential);
        sample.loss_area_m2 = Some(200.0);
        sample.loss_area_source_reference = Some("envelope".into());
        assert!(assess_building_performance(&sample).a0_check.is_none());
        sample.permit_application_after_2026_05_29 = true;
        let result = assess_building_performance(&sample);
        let a0 = result.a0_check.as_ref().unwrap();
        assert!(!a0.no_on_site_fossil_combustion);
        assert_eq!(a0.eligible, Some(false));
    }

    #[test]
    fn biomass_uses_bm_b_factors() {
        use crate::space_heating_chain::{BiomassAppliance, BiomassGenerator, BiomassLocation};
        let mut sample = input();
        let base = assess_building_performance(&sample);
        sample.space_heating.generator = Generator::Biomass(BiomassGenerator {
            appliance: BiomassAppliance::CentralBoiler,
            location: BiomassLocation::InsideThermalBoundary,
            annex_r_compliant_at_most_500_kw: true,
            annex_r_reference: "type test".into(),
            equipment_reference: "plate".into(),
            sole_heating_in_served_rooms: None,
            automatic_fuel_feed: true,
            auxiliary: Some(crate::space_heating_chain::OtherGeneratorAuxiliary {
                electrically_connected_devices: 1,
                nominal_power_kw: Some(15.0),
                source_reference: "plate".into(),
            }),
        });
        sample.space_heating.distribution_system = Some(none_on_site_system());
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let bm = result.space_heating.annual_biomass_kwh.unwrap();
        let heat: f64 = result
            .space_heating
            .monthly
            .iter()
            .map(|row| row.generator_output_kwh)
            .sum();
        assert!((bm - heat / 0.8).abs() < 1e-6);
        let renewable_delta = result.annual_renewable_primary_kwh.unwrap()
            - base.annual_renewable_primary_kwh.unwrap();
        assert!((renewable_delta - heat * 0.5).abs() < 1e-6);
        assert!(result.carriers.iter().any(|item| item.carrier == "bm"));
        assert_services_reconcile(&result);
    }

    fn cooling_system(kind: crate::space_cooling::CoolingGeneratorKind) -> CoolingSystem {
        use crate::space_cooling::{
            CoolingBalancing, CoolingControl, CoolingEmission, CoolingEmitter, CoolingGenerator,
        };
        CoolingSystem {
            emission: CoolingEmission {
                emitter: CoolingEmitter::OtherOrUnknown,
                balancing: CoolingBalancing::NotApplicable,
                control: CoolingControl::CentralWithRoomControl,
                fan_coil_count: 0,
                source_reference: "design".into(),
                edition2023: None,
            },
            distribution: None,
            generators: vec![CoolingGenerator {
                id: "cold".into(),
                generator: kind,
                capacity_kw: None,
                equipment_reference: "plate".into(),
            }],
            booster_heat_pump_extraction_kwh: Vec::new(),
            collective: None,
        }
    }

    #[test]
    fn several_cooling_systems_serve_their_own_zones() {
        use crate::space_heating_chain::ChainZone;
        let mut sample = input();
        let mut second = sample.space_heating.demand.clone();
        second.zone_id = "z2".into();
        sample.space_heating.additional_zones.push(ChainZone {
            demand: second,
            emission: sample.space_heating.emission.clone(),
            distribution: sample.space_heating.distribution.clone(),
        });
        sample.total_usable_floor_area_m2 *= 2.0;
        let first_zone = sample.space_heating.demand.zone_id.clone();
        let compression = || {
            cooling_system(CoolingGeneratorKind::Compression {
                heat_rejection: None,
                declared: None,
                performance: None,
            })
        };
        // One system for every zone.
        sample.cooling = Some(compression());
        let all = assess_building_performance(&sample);
        assert_eq!(all.status, "calculated_unverified", "{:?}", all.issues);
        let all_cooling = cooling_assessment(&sample, &all.space_heating).unwrap();
        let need = |assessment: &CoolingAssessment| -> f64 {
            assessment.months.iter().map(|row| row.need_kwh).sum()
        };
        // §10.2: a system serving only the first zone carries only its need;
        // the second zone is not cooled.
        sample.cooling = None;
        sample.cooling_systems = vec![ServedCoolingSystem {
            zone_ids: vec![first_zone.clone()],
            system: compression(),
        }];
        let one = assess_building_performance(&sample);
        assert_eq!(one.status, "calculated_unverified", "{:?}", one.issues);
        let one_cooling = cooling_assessment(&sample, &one.space_heating).unwrap();
        let zone_need: f64 = one
            .space_heating
            .demand
            .monthly
            .iter()
            .map(|row| row.cooling.need_kwh)
            .sum();
        assert!((need(&one_cooling) - zone_need).abs() < 1e-6);
        assert!(need(&one_cooling) < need(&all_cooling));
        assert_eq!(one_cooling.systems.len(), 1);
        assert_eq!(one_cooling.zone_booster_extraction_kwh.len(), 2);
        // Two systems: the needs add up to the one-system total.
        sample.cooling_systems.push(ServedCoolingSystem {
            zone_ids: vec!["z2".into()],
            system: compression(),
        });
        let two = assess_building_performance(&sample);
        assert_eq!(two.status, "calculated_unverified", "{:?}", two.issues);
        let two_cooling = cooling_assessment(&sample, &two.space_heating).unwrap();
        assert!((need(&two_cooling) - need(&all_cooling)).abs() < 1e-6);
        assert!(two_cooling
            .generator_shares
            .iter()
            .any(|item| item.id.starts_with("system1:")));
        // Validation: unknown zone, a zone twice and both inputs at once.
        sample.cooling_systems[1].zone_ids = vec![first_zone.clone(), "nope".into()];
        sample.cooling = Some(compression());
        let codes: Vec<&str> = assess_building_performance(&sample)
            .issues
            .iter()
            .map(|item| item.code)
            .collect();
        for code in [
            "cooling_zone_served_twice",
            "cooling_zone_unknown",
            "cooling_and_cooling_systems_exclusive",
        ] {
            assert!(codes.contains(&code), "{code} missing in {codes:?}");
        }
    }

    #[test]
    fn several_heating_systems_add_up_without_double_counting() {
        use crate::space_heating_chain::ChainZone;
        let base = input();
        let mut second = base.space_heating.demand.clone();
        second.zone_id = "z2".into();
        // Reference: one heating system serving both zones.
        let mut one = base.clone();
        one.space_heating.additional_zones.push(ChainZone {
            demand: second.clone(),
            emission: base.space_heating.emission.clone(),
            distribution: base.space_heating.distribution.clone(),
        });
        one.total_usable_floor_area_m2 *= 2.0;
        // §9.2: the second zone gets its own system with the same generator.
        let mut two = base.clone();
        let mut system = base.space_heating.clone();
        system.demand = second;
        system.additional_zones.clear();
        two.additional_heating_systems.push(system);
        two.total_usable_floor_area_m2 *= 2.0;
        let single = assess_building_performance(&one);
        let split = assess_building_performance(&two);
        assert_eq!(
            single.status, "calculated_unverified",
            "{:?}",
            single.issues
        );
        assert_eq!(split.status, "calculated_unverified", "{:?}", split.issues);
        let annual = |result: &BuildingPerformanceAssessment,
                      pick: fn(&crate::space_heating_chain::ChainMonth) -> f64|
         -> f64 { result.space_heating.monthly.iter().map(pick).sum() };
        let need = annual(&single, |row| row.heating_need_kwh);
        assert!(need > 0.0);
        // Each zone is counted once: the needs equal the one-system total
        // and are twice the single zone's need.
        assert!((annual(&split, |row| row.heating_need_kwh) - need).abs() < 1e-6 * need);
        let alone = assess_building_performance(&base);
        let zone_need: f64 = alone
            .space_heating
            .monthly
            .iter()
            .map(|row| row.heating_need_kwh)
            .sum();
        assert!((need - 2.0 * zone_need).abs() < 1e-6 * need);
        // The carriers of both systems are summed.
        let output = annual(&single, |row| row.generator_output_kwh);
        assert!((annual(&split, |row| row.generator_output_kwh) - output).abs() < 1e-6 * output);
        assert_eq!(split.space_heating.additional_zone_demands.len(), 1);
        // A zone entered in two systems is refused.
        let mut twice = two.clone();
        twice.additional_heating_systems[0].demand.zone_id =
            base.space_heating.demand.zone_id.clone();
        let codes: Vec<&str> = assess_building_performance(&twice)
            .issues
            .iter()
            .map(|item| item.code)
            .collect();
        assert!(codes.contains(&"heating_system_zone_twice"), "{codes:?}");
    }

    #[test]
    fn ambient_heat_is_booked_per_heating_system() {
        // A boiler serves zone 1, an outdoor-air heat pump zone 2: only the
        // heat pump's own output with its own COP gives ambient heat (5.31).
        let base = input();
        let mut second = base.space_heating.demand.clone();
        second.zone_id = "z2".into();
        let mut two = base.clone();
        let mut system = base.space_heating.clone();
        system.demand = second;
        system.additional_zones.clear();
        system.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: None,
            forfait: crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
                installation_year: None,
                installation_year_reference: None,
                generator_id: "hp".into(),
                classification_source_reference: "system design".into(),
                scope: crate::forfait_heat_pump_draft::TableScope::ResidentialAtMost25Kw,
                source: TableSource::OutdoorAir,
                sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
                design_supply_temperature_c: Some(35.0),
                source_correction_factor: None,
                source_correction_reference: None,
                collective_groundwater_source_type: None,
                thermal_capacity_kw: Some(8.0),
                capacity_source_reference: Some("rated".into()),
                collective_building_installation: Some(false),
                row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
                high_efficiency_evidence: None,
                source_temperature_c: None,
                source_temperature_evidence_reference: None,
                source_quality_declaration_reference: None,
                quality_declaration: None,
            },
            source_system: SourceSystem::Individual,
            source_system_reference: "own unit".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        two.additional_heating_systems.push(system);
        two.total_usable_floor_area_m2 *= 2.0;
        two.heat_pump_renewable = Some(HeatPumpRenewableEvidence {
            source_below_20_c: true,
            exhaust_air_source: false,
            source_reference: "unit".into(),
            combined_outdoor_and_exhaust_air: false,
            outdoor_air_heat_fraction: None,
            outdoor_air_fraction_reference: None,
        });
        let result = assess_building_performance(&two);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let systems = &result.space_heating.heat_pump_systems;
        assert_eq!(systems.len(), 1);
        assert!(!systems[0].ground_storage_source && !systems[0].collective_source);
        let cop = systems[0].generation_efficiency.unwrap();
        let expected: f64 = systems[0]
            .heat_pump_output_kwh
            .iter()
            .map(|out| out * (1.0 - 1.0 / cop))
            .sum();
        assert!(expected > 0.0);
        let ambient = result.annual_heat_pump_ambient_heat_kwh.unwrap();
        assert!(
            (ambient - expected).abs() < 1e-6 * expected.max(1.0),
            "{ambient} vs {expected}"
        );
    }

    #[test]
    fn regeneration_surcharge_follows_the_ground_storage_system() {
        use crate::space_heating_chain::ChainZone;
        let mut sample = input();
        let forfait = crate::forfait_heat_pump_draft::ForfaitHeatPumpDraftInput {
            installation_year: None,
            installation_year_reference: None,
            generator_id: "hp".into(),
            classification_source_reference: "system design".into(),
            scope: crate::forfait_heat_pump_draft::TableScope::ResidentialAtMost25Kw,
            // 10.84 concerns heat pumps with the ground storage as source.
            source: TableSource::Ground,
            sink: crate::forfait_heat_pump_draft::TableSink::Hydronic,
            design_supply_temperature_c: Some(35.0),
            source_correction_factor: Some(1.0),
            source_correction_reference: Some("annex V not applicable".into()),
            collective_groundwater_source_type: None,
            thermal_capacity_kw: Some(8.0),
            capacity_source_reference: Some("rated".into()),
            collective_building_installation: Some(false),
            row_variant: crate::forfait_heat_pump_draft::TableRowVariant::Base,
            high_efficiency_evidence: None,
            source_temperature_c: None,
            source_temperature_evidence_reference: None,
            source_quality_declaration_reference: None,
            quality_declaration: None,
        };
        sample.space_heating.generator = Generator::HeatPumpForfait(HeatPumpGenerator {
            regeneration: None,
            forfait,
            source_system: SourceSystem::Individual,
            source_system_reference: "own unit".into(),
            auxiliary_measurements: None,
            auxiliary: None,
        });
        sample.heat_pump_renewable = Some(HeatPumpRenewableEvidence {
            source_below_20_c: true,
            exhaust_air_source: false,
            source_reference: "unit".into(),
            combined_outdoor_and_exhaust_air: false,
            outdoor_air_heat_fraction: None,
            outdoor_air_fraction_reference: None,
        });
        let mut second = sample.space_heating.demand.clone();
        second.zone_id = "z2".into();
        sample.space_heating.additional_zones.push(ChainZone {
            demand: second,
            emission: sample.space_heating.emission.clone(),
            distribution: sample.space_heating.distribution.clone(),
        });
        sample.total_usable_floor_area_m2 *= 2.0;
        let first_zone = sample.space_heating.demand.zone_id.clone();
        let free = |heat_pump_source: bool| {
            cooling_system(CoolingGeneratorKind::FreeCooling {
                source: FreeCoolingSource::AquiferFrom2013,
                heat_pump_source,
                ground_above_zero_demonstrated: false,
            })
        };
        // System 0 is a compression machine; the ground storage is system 1.
        sample.cooling_systems = vec![
            ServedCoolingSystem {
                zone_ids: vec![first_zone],
                system: cooling_system(CoolingGeneratorKind::Compression {
                    heat_rejection: None,
                    declared: None,
                    performance: None,
                }),
            },
            ServedCoolingSystem {
                zone_ids: vec!["z2".into()],
                system: free(true),
            },
        ];
        let with = assess_building_performance(&sample);
        assert_eq!(with.status, "calculated_unverified", "{:?}", with.issues);
        let with_cooling = cooling_assessment(&sample, &with.space_heating).unwrap();
        sample.cooling_systems[1].system = free(false);
        let without = assess_building_performance(&sample);
        let without_cooling = cooling_assessment(&sample, &without.space_heating).unwrap();
        let extracted: f64 = with
            .space_heating
            .monthly
            .iter()
            .map(|row| (row.heat_pump_output_kwh - row.generator_electricity_kwh).max(0.0))
            .sum();
        let returned = with_cooling.regeneration_return_kwh.unwrap();
        let surcharge = crate::space_cooling::regeneration_surcharge_kwh(extracted, returned);
        assert!(surcharge > 0.0);
        // 10.85 April–September, booked on the ground-storage system.
        let july = with_cooling.systems[1].assessment.months[6].electricity_kwh
            - without_cooling.systems[1].assessment.months[6].electricity_kwh;
        assert!((july - surcharge).abs() < 1e-9);
        assert_eq!(
            with_cooling.systems[0].assessment.months[6].electricity_kwh,
            without_cooling.systems[0].assessment.months[6].electricity_kwh
        );
    }

    #[test]
    fn cooling_chain_adds_electricity_and_ambient_cold() {
        let mut sample = input();
        let base = assess_building_performance(&sample);
        sample.cooling = Some(cooling_system(CoolingGeneratorKind::FreeCooling {
            source: FreeCoolingSource::ClosedGroundLoop,
            heat_pump_source: false,
            ground_above_zero_demonstrated: false,
        }));
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let need = result.space_heating.demand.annual_cooling_need_kwh.unwrap();
        assert!(need > 0.0);
        let cooling = cooling_assessment(&sample, &result.space_heating).unwrap();
        let cold: f64 = cooling
            .months
            .iter()
            .map(|row| row.generator_cold_kwh)
            .sum();
        assert!(cold > need);
        let renewable_delta = result.annual_renewable_primary_kwh.unwrap()
            - base.annual_renewable_primary_kwh.unwrap();
        assert!((renewable_delta - cold).abs() < 1e-6);
        let el = |r: &BuildingPerformanceAssessment| -> f64 {
            r.carriers
                .iter()
                .filter(|item| item.carrier == "el")
                .map(|item| item.used_kwh)
                .sum()
        };
        assert!((el(&result) - el(&base) - cold / 10.0).abs() < 1e-6);
        sample.declared_uses.push(DeclaredUse {
            id: "cool".into(),
            service: Service::SpaceCooling,
            carrier: Carrier::El,
            monthly_kwh: vec![1.0; 12],
            source_reference: "x".into(),
        });
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "cooling_double_count"));
    }

    #[test]
    fn external_cold_uses_forfait_factor_and_chp_absorption_books_gas_and_electricity() {
        let mut sample = input();
        let base = assess_building_performance(&sample);
        sample.cooling = Some(cooling_system(CoolingGeneratorKind::ExternalCold));
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let cold: f64 = result
            .carriers
            .iter()
            .filter(|item| item.carrier == "dc")
            .map(|item| item.used_kwh)
            .sum();
        assert!(cold > 0.0);
        assert_services_reconcile(&result);
        assert!(result
            .energy_by_service
            .annual
            .iter()
            .any(|item| item.service == "cooling" && item.carrier == "dc"));
        let delta =
            result.annual_primary_fossil_kwh.unwrap() - base.annual_primary_fossil_kwh.unwrap();
        assert!((delta - cold * 1.45 / 3.0).abs() < 1e-6);
        assert_eq!(
            result.annual_renewable_primary_kwh,
            base.annual_renewable_primary_kwh
        );
        sample.cooling = Some(cooling_system(CoolingGeneratorKind::AbsorptionChp {
            chp: crate::space_cooling::ChpClass {
                power_kw: 50.0,
                built_after_2006: true,
                hre_declared: false,
                low_temperature: false,
            },
            heat_rejection: None,
            rating: None,
        }));
        let chp = assess_building_performance(&sample);
        assert_eq!(chp.status, "calculated_unverified", "{:?}", chp.issues);
        let cooling = cooling_assessment(&sample, &chp.space_heating).unwrap();
        // Table 9.31, 20–200 kW after 2006 HT: ε_th 0,49, ε_el 0,30; table
        // 10.30: fuel = cold / (1,00·0,49).
        let july = &cooling.months[6];
        assert!(july.chp_heat_kwh > 0.0);
        assert!((july.chp_heat_kwh - july.generator_cold_kwh / 0.49).abs() < 1e-6);
        assert!((july.chp_electricity_kwh - 0.30 * july.chp_heat_kwh).abs() < 1e-9);
        let gas = |result: &BuildingPerformanceAssessment| -> f64 {
            result
                .carriers
                .iter()
                .filter(|item| item.carrier == "gas")
                .map(|item| item.used_kwh)
                .sum()
        };
        let fuel: f64 = cooling.months.iter().map(|month| month.chp_heat_kwh).sum();
        let bacs = sample.bacs_factor;
        assert!((gas(&chp) - gas(&base) - bacs * fuel).abs() < 1e-6);
        // 16.11–16.13 credit only heating and hot-water CHP: the absorber's
        // CHP electricity is reported but not produced in the balance.
        let produced: f64 = chp
            .electricity_balance
            .iter()
            .map(|month| month.produced_kwh)
            .sum();
        let base_produced: f64 = base
            .electricity_balance
            .iter()
            .map(|month| month.produced_kwh)
            .sum();
        let chp_el: f64 = cooling
            .months
            .iter()
            .map(|month| month.chp_electricity_kwh)
            .sum();
        assert!(chp_el > 0.0);
        assert!((produced - base_produced).abs() < 1e-6);
        assert_eq!(
            chp.annual_renewable_primary_kwh,
            base.annual_renewable_primary_kwh
        );
    }

    #[test]
    fn active_cooling_must_match_the_calculated_generator() {
        let mut sample = input();
        sample.cooling = Some(cooling_system(CoolingGeneratorKind::ExternalCold));
        sample.active_cooling = Some(ActiveCoolingEvidence {
            system: crate::tojuli::ActiveCoolingSystem::SplitUnitsInEveryHabitableRoom,
            capacity: crate::tojuli::CoolingCapacityEvidence::DynamicCoolingLoad {
                source_reference: "cooling load calculation".into(),
            },
            source_reference: "design".into(),
        });
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "active_cooling_system_inconsistent"));
        sample.active_cooling.as_mut().unwrap().system =
            crate::tojuli::ActiveCoolingSystem::ExternalColdWithCoolingEmitter;
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        assert_eq!(result.tojuli_max_k, Some(0.0));

        // §5.7.1: an annex AA capacity that falls short gives no exemption;
        // TOjuli then follows 5.40 (this sample has no component transmission,
        // so it stays undetermined instead of 0).
        let window = sample.space_heating.demand.windows[0].id.clone();
        let calculation = |area_m2: f64, window_id: String| crate::annex_aa::AnnexAaInput {
            zone_id: None,
            construction_year: 2020,
            post_insulated: false,
            generator_capacity_kw: Some(0.0),
            effective_mass_kg_per_m2: None,
            rooms: vec![crate::annex_aa::AnnexAaRoom {
                id: "living".into(),
                area_m2,
                living: true,
                opaque_inner_area_m2: 20.0,
                windows: vec![crate::annex_aa::AnnexAaWindow {
                    window_id,
                    u_with_shutter_w_per_m2k: None,
                }],
                installed_capacity_kw: 0.0,
                roof_area_m2: None,
            }],
        };
        sample.active_cooling.as_mut().unwrap().capacity =
            crate::tojuli::CoolingCapacityEvidence::AnnexAa {
                calculation: Some(calculation(2.0, window)),
                zone_calculations: Vec::new(),
                source_reference: "annex AA".into(),
            };
        let short = assess_building_performance(&sample);
        assert_eq!(short.status, "calculated_unverified", "{:?}", short.issues);
        assert_ne!(short.tojuli_max_k, Some(0.0));
        assert!(short.tojuli[0]
            .issues
            .iter()
            .all(|item| item.code != "annex_aa_capacity_insufficient"));
        // An unknown window id rejects the evidence: TOjuli is not determined.
        sample.active_cooling.as_mut().unwrap().capacity =
            crate::tojuli::CoolingCapacityEvidence::AnnexAa {
                calculation: Some(calculation(40.0, "missing".into())),
                zone_calculations: Vec::new(),
                source_reference: "annex AA".into(),
            };
        let unknown = assess_building_performance(&sample);
        assert_eq!(unknown.tojuli[0].status, "invalid");
        assert!(unknown.tojuli[0]
            .issues
            .iter()
            .any(|item| item.code == "annex_aa_window_unknown"));
    }
    /// Annex AA is determined per cooled rekenzone (2025+C1 p. 1135): with two
    /// cooled zones each zone takes the calculation that names it.
    #[test]
    fn annex_aa_is_selected_per_cooled_zone() {
        use crate::annex_aa::{AnnexAaInput, AnnexAaRoom, AnnexAaWindow};
        use crate::space_heating_chain::ChainZone;
        use crate::tojuli::CoolingCapacityEvidence;
        let mut sample = input();
        sample.cooling = Some(cooling_system(CoolingGeneratorKind::ExternalCold));
        let first = sample.space_heating.demand.zone_id.clone();
        let mut second = sample.space_heating.demand.clone();
        second.zone_id = "z2".into();
        sample.space_heating.additional_zones.push(ChainZone {
            demand: second,
            emission: sample.space_heating.emission.clone(),
            distribution: sample.space_heating.distribution.clone(),
        });
        sample.total_usable_floor_area_m2 *= 2.0;
        let window = sample.space_heating.demand.windows[0].id.clone();
        let calculation = |zone_id: Option<&str>| AnnexAaInput {
            zone_id: zone_id.map(Into::into),
            construction_year: 2020,
            post_insulated: false,
            generator_capacity_kw: Some(100.0),
            effective_mass_kg_per_m2: None,
            rooms: vec![AnnexAaRoom {
                id: "living".into(),
                area_m2: 40.0,
                living: true,
                opaque_inner_area_m2: 20.0,
                windows: vec![AnnexAaWindow {
                    window_id: window.clone(),
                    u_with_shutter_w_per_m2k: None,
                }],
                installed_capacity_kw: 100.0,
                roof_area_m2: None,
            }],
        };
        let run = |calculation: Option<AnnexAaInput>, zones: Vec<AnnexAaInput>| {
            let mut sample = sample.clone();
            sample.active_cooling = Some(ActiveCoolingEvidence {
                system: crate::tojuli::ActiveCoolingSystem::ExternalColdWithCoolingEmitter,
                capacity: CoolingCapacityEvidence::AnnexAa {
                    calculation,
                    zone_calculations: zones,
                    source_reference: "annex AA".into(),
                },
                source_reference: "design".into(),
            });
            assess_building_performance(&sample)
        };
        let has = |result: &BuildingPerformanceAssessment, code: &str, path: &str| {
            result
                .issues
                .iter()
                .any(|item| item.code == code && item.path == path)
        };

        // One calculation per zone: both zones pass and TOjuli is 0.
        let both = run(
            None,
            vec![calculation(Some(&first)), calculation(Some("z2"))],
        );
        assert_eq!(both.status, "calculated_unverified", "{:?}", both.issues);
        assert_eq!(both.tojuli.len(), 2);
        assert!(both
            .tojuli
            .iter()
            .all(|zone| zone.max_tojuli_k == Some(0.0)));
        assert!(both.tojuli.iter().all(|zone| zone.annex_aa.is_some()));
        // `calculation` may name one of the zones itself.
        let mixed = run(
            Some(calculation(Some("z2"))),
            vec![calculation(Some(&first))],
        );
        assert_eq!(mixed.status, "calculated_unverified", "{:?}", mixed.issues);

        // Without a zone id the calculation cannot be placed.
        let unnamed = run(Some(calculation(None)), Vec::new());
        assert!(has(
            &unnamed,
            "annex_aa_zone_id_required",
            "activeCooling.capacity.calculation.zoneId"
        ));
        // A zone that is not cooled, or a zone named twice.
        let unknown = run(None, vec![calculation(Some("zx"))]);
        assert!(has(
            &unknown,
            "annex_aa_zone_unknown",
            "activeCooling.capacity.zoneCalculations[0].zoneId"
        ));
        let twice = run(None, vec![calculation(Some("z2")), calculation(Some("z2"))]);
        assert!(has(
            &twice,
            "annex_aa_zone_duplicate",
            "activeCooling.capacity.zoneCalculations[1].zoneId"
        ));
        // A cooled zone without its own calculation has no capacity proof.
        let missing = run(None, vec![calculation(Some(&first))]);
        assert_eq!(missing.tojuli[0].max_tojuli_k, Some(0.0));
        assert!(missing.tojuli[1]
            .issues
            .iter()
            .any(|item| item.code == "annex_aa_zone_calculation_required"
                && item.path == "activeCooling.capacity.zoneCalculations"));

        // One cooled zone keeps the single calculation without an id.
        let mut single = sample.clone();
        single.space_heating.additional_zones.clear();
        single.total_usable_floor_area_m2 /= 2.0;
        single.active_cooling = Some(ActiveCoolingEvidence {
            system: crate::tojuli::ActiveCoolingSystem::ExternalColdWithCoolingEmitter,
            capacity: CoolingCapacityEvidence::AnnexAa {
                calculation: Some(calculation(None)),
                zone_calculations: Vec::new(),
                source_reference: "annex AA".into(),
            },
            source_reference: "design".into(),
        });
        let single = assess_building_performance(&single);
        assert_eq!(
            single.status, "calculated_unverified",
            "{:?}",
            single.issues
        );
        assert_eq!(single.tojuli_max_k, Some(0.0));
    }

    #[test]
    fn review_fixes_bacs_on_district_heat_and_consistency_checks() {
        use crate::space_heating_chain::ExternalHeatGenerator;
        let mut sample = input();
        sample.space_heating.generator = Generator::ExternalHeat(ExternalHeatGenerator {
            supplier_reference: "contract".into(),
            quality_declaration_present: false,
            auxiliary: Some(crate::space_heating_chain::OtherGeneratorAuxiliary {
                electrically_connected_devices: 1,
                nominal_power_kw: None,
                source_reference: "delivery set".into(),
            }),
        });
        sample.space_heating.distribution_system = Some(none_on_site_system());
        sample.bacs_factor = 1.05;
        // §5.5.8: 1,05 is for utility buildings only.
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "bacs_factor_residential_invalid"));
        sample.calculation_scope = CalculationScope::Utility;
        let weighted = assess_building_performance(&sample);
        sample.bacs_factor = 1.0;
        let plain = assess_building_performance(&sample);
        let heat = plain.space_heating.annual_district_heat_kwh.unwrap();
        let aux = plain
            .space_heating
            .annual_auxiliary_electricity_kwh
            .unwrap();
        let delta =
            weighted.annual_primary_fossil_kwh.unwrap() - plain.annual_primary_fossil_kwh.unwrap();
        // f_BACS weights the heat and the auxiliary energy of space heating.
        assert!(
            (delta - 0.05 * (heat * 0.9 + aux * 1.45)).abs() < 1e-6,
            "{delta}"
        );

        let mut cooled = input();
        cooled.active_cooling = Some(ActiveCoolingEvidence {
            system: crate::tojuli::ActiveCoolingSystem::SplitUnitsInEveryHabitableRoom,
            capacity: crate::tojuli::CoolingCapacityEvidence::DynamicCoolingLoad {
                source_reference: "cooling load calculation".into(),
            },
            source_reference: "design".into(),
        });
        assert!(assess_building_performance(&cooled)
            .issues
            .iter()
            .any(|item| item.code == "active_cooling_without_cooling_system"));
    }

    #[test]
    fn utility_lighting_adds_electricity_and_is_rejected_for_dwellings() {
        use crate::lighting::{
            Daylight, InstalledPower, LightingZone, Occupancy, ParasiticPower, SwitchControl,
            UseArea, ZoneLighting,
        };
        let mut sample = input();
        let zone_id = sample.space_heating.demand.zone_id.clone();
        let lighting = ZoneLighting {
            zone_id,
            functions: vec![UseArea {
                function: LabelFunction::Office,
                area_m2: 100.0,
            }],
            lighting_zones: vec![LightingZone {
                id: "open-plan".into(),
                area_m2: 100.0,
                power: InstalledPower::Forfait {
                    led_from_2017: false,
                },
                parasitic: ParasiticPower::Forfait,
                occupancy: Occupancy {
                    control: SwitchControl::ManualOrUnknown,
                    central_on_control: true,
                    large_office_group: false,
                },
                daylight: Daylight::None,
                extracted_luminaires: false,
                constant_illuminance: None,
            }],
            source_reference: "lighting plan".into(),
            burning_hours_factor: None,
        };
        sample.lighting = vec![lighting];
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "residential_lighting_must_be_omitted"));
        sample.calculation_scope = CalculationScope::Utility;
        sample.label_function = Some(LabelFunction::Office);
        let mut base_input = sample.clone();
        base_input.lighting.clear();
        let base = assess_building_performance(&base_input);
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        // 16 W/m² · 100 m² · (2 200 + 300) h + 2,5 kWh/m² · 100 m².
        let expected = 1600.0 * 2500.0 / 1000.0 + 250.0;
        assert!((result.lighting[0].annual_kwh - expected).abs() < 1e-9);
        let el = |r: &BuildingPerformanceAssessment| -> f64 {
            r.carriers
                .iter()
                .filter(|item| item.carrier == "el")
                .map(|item| item.used_kwh)
                .sum()
        };
        assert!((el(&result) - el(&base) - expected).abs() < 1e-6);

        // 7.28: the chapter 14 gain enters the utility internal gains.
        let demand = &mut sample.space_heating.demand;
        demand.usage_function = crate::monthly_demand::UsageFunction::Office;
        demand.dwelling_type = None;
        demand.setpoints.heating_c = 21.0;
        demand.internal_gains = InternalGains::Utility {
            lighting: UtilityLighting::Chapter14,
            hot_water_recoverable_kwh: Vec::new(),
            source_reference: "tables 7.2/7.3".into(),
        };
        let area = demand.usable_floor_area_m2;
        let coupled = assess_building_performance(&sample);
        assert_eq!(
            coupled.status, "calculated_unverified",
            "{:?}",
            coupled.issues
        );
        let gain_w = coupled.lighting[0].internal_gain_w;
        assert!((gain_w - 0.3 * expected * 1000.0 / 8760.0).abs() < 1e-9);
        let january = coupled.space_heating.demand.monthly[0].internal_gains_kwh;
        assert!((january - (5.5 * area + gain_w) * 744.0 / 1000.0).abs() < 1e-9);
    }

    #[test]
    fn mixed_pv_routes_are_rejected() {
        let mut sample = input();
        sample.pv_systems.push(PvSystem {
            id: "roof-pv".into(),
            peak_power: crate::pv::PeakPower::Panels {
                panel_peak_power_w: 300.0,
                panel_count: 10,
            },
            azimuth_deg: 180.0,
            tilt_deg: 35.0,
            mounting: crate::pv::PvMounting::ModeratelyVentilated,
            obstruction_factors: vec![1.0],
            obstruction: None,
            collective: None,
            pvt: None,
            source_reference: "datasheet".into(),
        });
        assert!(assess_building_performance(&sample)
            .issues
            .iter()
            .any(|item| item.code == "pv_route_mixed"));
    }
    #[test]
    fn edition_2024_drops_storage_credit_and_switches_co2() {
        use crate::norm_versions::NormVersion;
        let mut sample = input();
        sample.battery_storage_present = true;
        sample.storage = Some(EnergyStorage {
            building_bound_electrical_kwh: 3.0,
            building_bound_thermal_kwh: 2.5,
            source_reference: "installation".into(),
        });
        let current = assess_building_performance(&sample);
        sample.norm_version = NormVersion::V2024;
        let legacy = assess_building_performance(&sample);
        assert_eq!(
            legacy.status, "calculated_unverified",
            "{:?}",
            legacy.issues
        );
        assert_eq!(legacy.target_norm_version, "NTA 8800:2024 met INT-V1:2024");
        assert!(!legacy.registration_eligible);
        // 5.14a/5.14b (2025+C1 p. 85–87) do not exist in 2024 (5.10, p. 84–86).
        let credit = current.annual_storage_correction_kwh.unwrap();
        assert!(credit > 0.0);
        assert_eq!(legacy.annual_storage_correction_kwh, Some(0.0));
        assert!(
            (legacy.annual_primary_fossil_kwh.unwrap()
                - current.annual_primary_fossil_kwh.unwrap()
                - credit)
                .abs()
                < 1e-9
        );
        // Table 5.3: K_CO2 el 0,34 / gas 0,183 (2024 p. 94) instead of
        // 0,268 / 0,218 (2025+C1 p. 96); BENG figures do not use it.
        assert_ne!(legacy.annual_co2_kg, current.annual_co2_kg);
        // Indicators new in 2025+C1 are absent.
        assert!(legacy.chapter5.is_none());
        assert!(legacy.annual_final_energy_kwh.is_none());
        // 5.5.8 (2025+C1 p. 89–91): f_BACS has no 2024 counterpart.
        sample.bacs_factor = 1.05;
        let refused = assess_building_performance(&sample);
        assert!(refused
            .issues
            .iter()
            .any(|item| item.code == "route_not_in_edition" && item.path == "bacsFactor"));
    }

    #[test]
    fn storage_correction_follows_5_14a() {
        let mut sample = input();
        let base = assess_building_performance(&sample);
        sample.battery_storage_present = true;
        sample.storage = Some(EnergyStorage {
            building_bound_electrical_kwh: 3.0,
            building_bound_thermal_kwh: 2.5,
            source_reference: "installation".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let expected: f64 = result
            .electricity_balance
            .iter()
            .map(|row| row.produced_kwh.min(row.used_kwh) * 0.05)
            .sum();
        assert!(expected > 0.0);
        assert!((result.annual_storage_correction_kwh.unwrap() - expected).abs() < 1e-9);
        assert!(
            (base.annual_primary_fossil_kwh.unwrap()
                - result.annual_primary_fossil_kwh.unwrap()
                - expected)
                .abs()
                < 1e-9
        );
        // The correction is not part of the CO2 emission.
        assert_eq!(result.annual_co2_kg, base.annual_co2_kg);
        // Exactly 5 kWh is included in the §5.14a threshold.
        sample.storage.as_mut().unwrap().building_bound_thermal_kwh = 2.0;
        let threshold = assess_building_performance(&sample);
        assert_eq!(
            threshold.status, "calculated_unverified",
            "{:?}",
            threshold.issues
        );
        assert!((threshold.annual_storage_correction_kwh.unwrap() - expected).abs() < 1e-9);
        // Below 5 kWh in total: f_BAT;cor = 0, no error.
        sample.storage.as_mut().unwrap().building_bound_thermal_kwh = 1.0;
        let small = assess_building_performance(&sample);
        assert_eq!(small.annual_storage_correction_kwh, Some(0.0));
        assert_eq!(
            small.annual_primary_fossil_kwh,
            base.annual_primary_fossil_kwh
        );
    }

    #[test]
    fn overflowing_storage_capacity_sum_withholds_performance() {
        let mut sample = input();
        sample.battery_storage_present = true;
        sample.storage = Some(EnergyStorage {
            building_bound_electrical_kwh: f64::MAX,
            building_bound_thermal_kwh: f64::MAX,
            source_reference: "installation".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result.annual_storage_correction_kwh.is_none());
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(result
            .issues
            .iter()
            .any(|item| { item.code == "storage_capacity_invalid" && item.path == "storage" }));
    }

    #[test]
    fn overflowing_annual_declared_streams_are_refused_at_the_input_path() {
        let mut sample = input();
        sample.declared_uses[0].monthly_kwh = vec![f64::MAX; 12];
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "annual_energy_overflow"
                && item.path == "declaredUses[0].monthlyKwh"));

        let mut sample = input();
        sample.declared_renewable_heat.push(DeclaredRenewableHeat {
            id: "ambient".into(),
            monthly_kwh: vec![f64::MAX; 12],
            source_reference: "synthetic".into(),
        });
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "annual_energy_overflow"
                && item.path == "declaredRenewableHeat[0].monthlyKwh"));

        let mut sample = input();
        sample.on_site_production[0].monthly_kwh = vec![f64::MAX; 12];
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "annual_energy_overflow"
                && item.path == "onSiteProduction[0].monthlyKwh"));
    }

    #[test]
    fn overflowing_aggregate_declared_streams_are_refused_at_the_collection_path() {
        let mut sample = input();
        sample.declared_uses[0].monthly_kwh = vec![1.0e307; 12];
        let mut second = sample.declared_uses[0].clone();
        second.id = "second-use".into();
        sample.declared_uses.push(second);
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result.annual_primary_fossil_kwh.is_none());
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "annual_energy_overflow" && item.path == "declaredUses"));

        let mut sample = input();
        for id in ["first-heat", "second-heat"] {
            sample.declared_renewable_heat.push(DeclaredRenewableHeat {
                id: id.into(),
                monthly_kwh: vec![1.0e307; 12],
                source_reference: "synthetic".into(),
            });
        }
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "annual_energy_overflow"
                && item.path == "declaredRenewableHeat"));

        let mut sample = input();
        sample.on_site_production[0].monthly_kwh = vec![1.0e307; 12];
        let mut second = sample.on_site_production[0].clone();
        second.id = "second-production".into();
        sample.on_site_production.push(second);
        let result = assess_building_performance(&sample);
        assert_eq!(result.status, "invalid");
        assert!(result
            .issues
            .iter()
            .any(|item| item.code == "annual_energy_overflow" && item.path == "onSiteProduction"));
    }

    #[test]
    fn co2_emission_uses_table_5_3() {
        let result = assess_building_performance(&input());
        assert_eq!(
            result.status, "calculated_unverified",
            "{:?}",
            result.issues
        );
        let mut expected = 0.0;
        for row in &result.carriers {
            expected += row.delivered_kwh
                * match row.carrier {
                    "el" => 0.268,
                    "gas" => 0.218,
                    "oil" => 0.326,
                    other => panic!("unexpected carrier {other}"),
                };
        }
        let exported: f64 = result
            .electricity_balance
            .iter()
            .map(|row| row.exported_kwh)
            .sum();
        expected -= exported * 0.268;
        assert!((result.annual_co2_kg.unwrap() - expected).abs() < 1e-9);
        assert!((result.co2_kg_per_m2.unwrap() - expected / 100.0).abs() < 1e-9);
    }
}
