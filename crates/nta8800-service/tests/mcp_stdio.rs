//! Spawns the `mcp` binary and talks MCP (JSON-RPC over stdio) to it:
//! initialize, tools/list, three tools/call, resources/list and resources/read.

use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{json, Value};

struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

impl Server {
    fn start() -> Self {
        Self::start_with(&[])
    }

    fn start_with(env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mcp"));
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start mcp binary");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn send_raw(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// The next message on stdout; panics after 60 s, which is what a
    /// client without an answer would do.
    fn next(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(60))
            .expect("the server answers");
        serde_json::from_str(&line).unwrap()
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("no answer to {method}"));
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method}: {message}");
                return message["result"].clone();
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn example_project() -> Value {
    let path = format!(
        "{}/../../training-data/nta8800-example-terraced-dwelling.json",
        env!("CARGO_MANIFEST_DIR")
    );
    fn strip(value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .filter(|(_, item)| !item.is_null())
                    .map(|(key, item)| (key, strip(item)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(strip).collect()),
            other => other,
        }
    }
    strip(serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap())
}

#[test]
fn space_heating_mcp_refuses_invalid_regeneration_without_panicking() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-space-heating-chain-synthetic.json"
    ))
    .unwrap();
    input["generator"] = json!({
        "kind": "heat_pump_forfait",
        "forfait": {
            "generatorId": "hp",
            "classificationSourceReference": "system design",
            "scope": "residential_at_most25_kw",
            "source": "ground",
            "sink": "hydronic",
            "designSupplyTemperatureC": 35.0,
            "thermalCapacityKw": 8.0,
            "capacitySourceReference": "rated capacity",
            "collectiveBuildingInstallation": false
        },
        "sourceSystem": "individual",
        "sourceSystemReference": "own borehole",
        "regeneration": {
            "solar": [{
                "collectorAreaM2": 10.0,
                "azimuthDeg": 180.0,
                "tiltDeg": 45.0,
                "obstructionFactors": [],
                "sourceReference": "datasheet"
            }],
            "sourceReference": "design"
        }
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"regeneration-audit-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_space_heating_chain", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["monthly"].as_array().is_some_and(Vec::is_empty));
    assert!(assessment["generationEfficiency"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "regeneration_obstruction_invalid"
                && issue["path"] == "generator.regeneration.solar[0].obstructionFactors"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn space_heating_mcp_refuses_overflowing_regeneration() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-space-heating-chain-synthetic.json"
    ))
    .unwrap();
    input["generator"] = json!({
        "kind": "heat_pump_forfait",
        "forfait": {
            "generatorId": "hp",
            "classificationSourceReference": "system design",
            "scope": "residential_at_most25_kw",
            "source": "ground",
            "sink": "hydronic",
            "designSupplyTemperatureC": 35.0,
            "thermalCapacityKw": 8.0,
            "capacitySourceReference": "rated capacity",
            "collectiveBuildingInstallation": false
        },
        "sourceSystem": "individual",
        "sourceSystemReference": "own borehole",
        "regeneration": {
            "solar": [{
                "collectorAreaM2": f64::MAX,
                "azimuthDeg": 180.0,
                "tiltDeg": 45.0,
                "obstructionFactors": [1.0],
                "sourceReference": "datasheet"
            }],
            "sourceReference": "design"
        }
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"regeneration-overflow-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_space_heating_chain", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["monthly"].as_array().is_some_and(Vec::is_empty));
    assert!(assessment["generationEfficiency"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "regeneration_arithmetic_overflow"
                && issue["path"] == "generator.regeneration"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_refuses_overflowing_storage_capacity_sum() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();
    input["batteryStoragePresent"] = json!(true);
    input["storage"] = json!({
        "buildingBoundElectricalKwh": f64::MAX,
        "buildingBoundThermalKwh": f64::MAX,
        "sourceReference": "installation"
    });

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"storage-overflow-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["annualStorageCorrectionKwh"].is_null());
    assert!(assessment["annualPrimaryFossilKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "storage_capacity_invalid" && issue["path"] == "storage"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_refuses_overflowing_annual_declared_use() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();
    input["declaredUses"][0]["monthlyKwh"] = json!(vec![f64::MAX; 12]);

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"annual-use-overflow-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["annualPrimaryFossilKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "annual_energy_overflow"
                && issue["path"] == "declaredUses[0].monthlyKwh"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_refuses_overflowing_aggregate_production() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();
    input["onSiteProduction"][0]["monthlyKwh"] = json!(vec![1.0e307; 12]);
    let mut second = input["onSiteProduction"][0].clone();
    second["id"] = json!("second-production");
    input["onSiteProduction"]
        .as_array_mut()
        .unwrap()
        .push(second);

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"aggregate-production-overflow-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["annualPrimaryFossilKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "annual_energy_overflow" && issue["path"] == "onSiteProduction"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_refuses_invalid_label_function_area() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();
    input["labelFunctions"] = json!([{"function":"residential", "areaM2":0.0}]);

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"label-area-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["annualPrimaryFossilKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "label_function_areas_invalid" && issue["path"] == "labelFunctions"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_refuses_utility_label_function_on_residential_scope() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();
    input["labelFunctions"] = json!([{"function":"office", "areaM2":100.0}]);

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"residential-label-scope-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["annualPrimaryFossilKwh"].is_null());
    assert!(assessment["indicativeLabelClass"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "label_function_scope_mismatch" && issue["path"] == "labelFunctions"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_points_utility_single_label_error_to_its_field() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();
    input["calculationScope"] = json!("utility");
    input["labelFunction"] = json!("residential");
    input["labelFunctions"] = json!([]);

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"utility-single-label-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["annualPrimaryFossilKwh"].is_null());
    let issues = assessment["issues"].as_array().unwrap();
    assert!(issues.iter().any(|issue| {
        issue["code"] == "label_function_scope_mismatch" && issue["path"] == "labelFunction"
    }));
    assert!(!issues
        .iter()
        .any(|issue| issue["code"] == "label_functions_residential_in_utility"));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn building_performance_mcp_reports_unknown_functions_at_their_input_paths() {
    let base: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-building-performance-synthetic.json"
    ))
    .unwrap();

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"unknown-label-function-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    for (id, field, path, value) in [
        (
            2,
            "labelFunctions",
            "input.labelFunctions[0].function",
            json!([{"function":"unrecognised_function", "areaM2":100.0}]),
        ),
        (
            3,
            "bblFunctions",
            "input.bblFunctions[0].function",
            json!([{"function":"unrecognised_function", "areaM2":100.0}]),
        ),
        (
            4,
            "bblFunction",
            "input.bblFunction",
            json!("unrecognised_function"),
        ),
        (
            5,
            "labelFunction",
            "input.labelFunction",
            json!("unrecognised_function"),
        ),
    ] {
        let mut input = base.clone();
        input[field] = value;
        let response = server.request(
            id,
            "tools/call",
            json!({"name":"calculate_building_performance", "arguments":{"input":input}}),
        );
        assert_eq!(response["isError"], true, "{field}: {response}");
        let error = &response["structuredContent"];
        assert_eq!(
            error["code"], "invalid_request_shape",
            "{field}: {response}"
        );
        assert_eq!(error["path"], path, "{field}: {response}");
        assert!(
            error.get("annualPrimaryFossilKwh").is_none(),
            "{field}: {response}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap())
                .unwrap(),
            *error
        );
    }
}

#[test]
fn annex_q_mcp_requires_individual_ground_source_for_regeneration() {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-space-heating-chain-annex-q-synthetic.json"
    ))
    .unwrap();
    input["generator"]
        .as_object_mut()
        .unwrap()
        .remove("sourceSystem");

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"annex-q-source-audit-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"calculate_space_heating_chain", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["monthly"].as_array().is_some_and(Vec::is_empty));
    assert!(assessment["generationEfficiency"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "regeneration_requires_ground_source"
                && issue["path"] == "generator.regeneration"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn gas_pump_mcp_preserves_non_applicable_source_reference_path() {
    let input = json!({
        "generatorId":"gwp-1", "drive":"gas_engine", "application":"utility",
        "applicationReference":"building installation schedule",
        "collectiveBuildingInstallation":false, "externalHeatSupply":false,
        "thermalCapacityKw":40.0, "capacityReference":"plate",
        "source":"ground", "sourceReference":"product schedule",
        "designSupplyTemperatureC":35.0, "designSupplyReference":"heating design",
        "sourceCorrectionReference":"unrelated source note"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"gas-pump-audit-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"diagnose_gas_heat_pump_forfait_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_correction_not_applicable"
                && issue["path"] == "sourceCorrectionReference"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn electric_pump_mcp_checks_groundwater_source_factor_and_type() {
    let mut input = json!({
        "generatorId":"hp-groundwater", "classificationSourceReference":"source design",
        "scope":"residential_at_most25_kw", "source":"groundwater_below15_c",
        "sink":"hydronic", "designSupplyTemperatureC":35.0,
        "sourceTemperatureC":10.0,
        "sourceTemperatureEvidenceReference":"source design",
        "sourceCorrectionFactor":1.02,
        "sourceCorrectionReference":"source design",
        "thermalCapacityKw":10.0,
        "capacitySourceReference":"device plate",
        "collectiveBuildingInstallation":false
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"groundwater-factor-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({
            "name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_correction_invalid"
                && issue["path"] == "sourceCorrectionFactor"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["sourceCorrectionFactor"] = json!(1.04);
    let response = server.request(
        3,
        "tools/call",
        json!({"name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "collective_groundwater_source_type_required"
                && issue["path"] == "collectiveGroundwaterSourceType"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["collectiveGroundwaterSourceType"] = json!("recirculation");
    let response = server.request(
        4,
        "tools/call",
        json!({"name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "collective_groundwater_source_factor_mismatch"
                && issue["path"] == "collectiveGroundwaterSourceType"
        }));

    input["collectiveGroundwaterSourceType"] = json!("doublet");
    let response = server.request(
        5,
        "tools/call",
        json!({"name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "input_valid");
    assert!(assessment["correctedCop"].as_f64().is_some());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn electric_pump_mcp_preserves_non_applicable_source_reference_paths() {
    let input = json!({
        "generatorId":"hp-1", "classificationSourceReference":"system design",
        "scope":"utility_collective_or_over25_kw", "source":"outdoor_air",
        "sink":"hydronic", "designSupplyTemperatureC":35.0,
        "sourceCorrectionReference":"unrelated source note"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"electric-pump-audit-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_correction_not_applicable"
                && issue["path"] == "sourceCorrectionReference"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    let response = server.request(
        3,
        "tools/call",
        json!({
            "name":"diagnose_forfait_heat_pump_draft",
            "arguments":{"input":{
                "generatorId":"hp-1", "classificationSourceReference":"system design",
                "scope":"utility_collective_or_over25_kw", "source":"outdoor_air",
                "sink":"hydronic", "designSupplyTemperatureC":35.0,
                "sourceQualityDeclarationReference":"unrelated declaration"
            }}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_quality_declaration_not_applicable"
                && issue["path"] == "sourceQualityDeclarationReference"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    let response = server.request(
        4,
        "tools/call",
        json!({
            "name":"diagnose_forfait_heat_pump_draft",
            "arguments":{"input":{
                "generatorId":"hp-groundwater", "classificationSourceReference":"source design",
                "scope":"utility_collective_or_over25_kw", "source":"groundwater_below15_c",
                "sink":"hydronic", "designSupplyTemperatureC":35.0,
                "sourceTemperatureC":10.0,
                "sourceTemperatureEvidenceReference":"source design",
                "sourceQualityDeclarationReference":"  "
            }}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_required"
                && issue["path"] == "sourceQualityDeclarationReference"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn electric_pump_mcp_uses_declared_cop_and_rejects_blank_declaration_reference() {
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"electric-declaration-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let mut input = json!({
        "generatorId":"hp-air", "classificationSourceReference":"design sheet",
        "scope":"residential_at_most25_kw", "source":"outdoor_air", "sink":"hydronic",
        "designSupplyTemperatureC":35.0,
        "qualityDeclaration":{
            "declarationReference":"BCRG 0000/01", "generationEfficiency":4.349,
            "energyFraction":1.0, "auxiliaryKwhPerYear":30.0
        }
    });
    let response = server.request(
        2,
        "tools/call",
        json!({"name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "input_valid");
    assert_eq!(
        assessment["scope"],
        "edition_specific_electric_heat_pump_forfait_lookup_only"
    );
    assert!((assessment["correctedCop"].as_f64().unwrap() - 4.30).abs() < 1e-9);
    assert_eq!(assessment["bengCalculationAvailable"], false);
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["qualityDeclaration"]["declarationReference"] = json!("  ");
    let response = server.request(
        3,
        "tools/call",
        json!({"name":"diagnose_forfait_heat_pump_draft", "arguments":{"input":input}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_required"
                && issue["path"] == "qualityDeclaration.declarationReference"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn electric_pump_mcp_rejects_legacy_groundwater_temperature_fields() {
    let input = json!({
        "generatorId":"hp-legacy", "classificationSourceReference":"system design",
        "scope":"utility_collective_or_over25_kw", "source":"groundwater_below15_c",
        "sink":"hydronic", "designSupplyTemperatureC":35.0,
        "sourceTemperatureC":10.0,
        "sourceTemperatureEvidenceReference":"unrelated meter"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"legacy-electric-pump-audit-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({
            "name":"diagnose_forfait_heat_pump_draft",
            "arguments":{"input":input, "normVersion":"2022"}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["correctedCop"].is_null());
    for path in ["sourceTemperatureC", "sourceTemperatureEvidenceReference"] {
        assert!(assessment["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| {
                issue["code"] == "source_temperature_not_applicable" && issue["path"] == path
            }));
    }
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn oil_boiler_mcp_reports_oil_scope_and_carrier_in_both_diagnostics() {
    let boiler = json!({
        "generatorId":"oil-boiler", "role":"individual_main",
        "location":"inside_thermal_boundary", "kind":"conventional", "fuel":"oil",
        "averageDesignEmissionTemperatureC":45.0, "emissionCircuit":"direct",
        "equipmentReference":"boiler plate", "locationReference":"site inspection",
        "temperatureAndCircuitReference":"heating design", "pilotFlamePresent":false
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"oil-boiler-test", "version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let lookup = server.request(
        2,
        "tools/call",
        json!({"name":"diagnose_boiler_forfait_draft", "arguments":{"input":boiler}}),
    );
    assert_eq!(lookup["isError"], false, "{lookup}");
    assert_eq!(lookup["structuredContent"]["generationEfficiency"], 0.75);
    assert!(lookup["structuredContent"]["scope"]
        .as_str()
        .unwrap()
        .contains("oil_water_boiler"));
    let monthly = server.request(
        3,
        "tools/call",
        json!({"name":"diagnose_boiler_forfait_monthly_draft", "arguments":{"input":{
            "boiler":boiler,
            "generatorOutputKwh":(1..=12).map(|month| json!({"month":month,"energyKwh":300.0})).collect::<Vec<_>>(),
            "generatorOutputReference":"dispatch ledger"
        }}}),
    );
    assert_eq!(monthly["isError"], false, "{monthly}");
    let assessment = &monthly["structuredContent"];
    assert!(assessment["scope"]
        .as_str()
        .unwrap()
        .contains("oil_water_boiler"));
    assert_eq!(assessment["monthly"][0]["inputNaturalGasKwh"], 0.0);
    assert_eq!(assessment["monthly"][0]["pilotFlameNaturalGasKwh"], 0.0);
    assert_eq!(assessment["monthly"][0]["inputOilKwh"], 400.0);
    assert_eq!(
        serde_json::from_str::<Value>(monthly["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn legacy_gas_monthly_mcp_rejects_ignored_collective_temperature_evidence() {
    let mut input = json!({
        "forfait": {
            "generatorId":"ga-1", "drive":"gas_engine", "application":"utility",
            "applicationReference":"office design", "collectiveBuildingInstallation":false,
            "externalHeatSupply":false, "thermalCapacityKw":40.0, "capacityReference":"plate",
            "source":"ground", "sourceReference":"source design",
            "designSupplyTemperatureC":35.0, "designSupplyReference":"heating design"
        },
        "generatorOutputKwh":(1..=12).map(|month| json!({"month":month,"energyKwh":1000.0})).collect::<Vec<_>>(),
        "generatorOutputReference":"heat meter", "sourceSystem":"collective_ground",
        "sourceSystemReference":"source design", "collectiveSourceTemperatureC":14.9,
        "collectiveSourceTemperatureReference":"temperature measurement"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"legacy-gas-monthly-audit-test","version":"1"}
        }),
    );
    server.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    let call = |input: &Value| {
        json!({
            "name":"diagnose_gas_heat_pump_monthly_draft",
            "arguments":{"input":input, "normVersion":"2024"}
        })
    };
    let refused = server.request(2, "tools/call", call(&input));
    assert_eq!(refused["isError"], true, "{refused}");
    let assessment = &refused["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert_eq!(
        assessment["scope"],
        "edition_specific_equation_9_62_gas_pump_terms_without_carrier_allocation"
    );
    assert_eq!(
        assessment["draftSource"],
        "NTA 8800:2024 met INT-V1:2024, hoofdstuk 9"
    );
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    for path in [
        "collectiveSourceTemperatureC",
        "collectiveSourceTemperatureReference",
    ] {
        assert!(assessment["issues"].as_array().unwrap().iter().any(|item| {
            item["code"] == "collective_source_temperature_not_applicable" && item["path"] == path
        }));
    }
    assert_eq!(
        serde_json::from_str::<Value>(refused["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input
        .as_object_mut()
        .unwrap()
        .remove("collectiveSourceTemperatureC");
    input
        .as_object_mut()
        .unwrap()
        .remove("collectiveSourceTemperatureReference");
    let valid = server.request(3, "tools/call", call(&input));
    assert_eq!(valid["isError"], false, "{valid}");
    assert_eq!(valid["structuredContent"]["status"], "diagnostic_valid");
    assert_eq!(
        valid["structuredContent"]["collectiveSourceCorrectionFactor"],
        0.0
    );
}

#[test]
fn gas_auxiliary_mcp_preserves_invalid_month_path_without_partial_results() {
    let mut months = (1..=12)
        .map(|month| {
            json!({
                "month": month,
                "hours": nta8800_core::climate::MONTH_HOURS[(month - 1) as usize],
                "generatorOutputKwh": 1000.0
            })
        })
        .collect::<Vec<_>>();
    months[0]["month"] = json!(0);
    let mut input = json!({
        "generatorId": "ga-1", "drive": "absorption", "nominalThermalCapacityKw": 20.0,
        "capacityReference": "plate", "standbyElectronicsW": 10.0,
        "burnerAuxiliaryWPerKw": 1.0, "solutionPumpWPerKw": 0.0,
        "coefficientsReference": "draft 9.6.8.2.3", "meanModulation": 1.0,
        "modulationReference": "draft 9.6.8.2.3", "buildingShare": 1.0,
        "buildingShareReference": "whole building", "forfaitCopUsed": true,
        "monthHoursReference": "hour schedule", "generatorOutputReference": "generator ledger",
        "months": months
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "gas-auxiliary-audit-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let response = server.request(
        2,
        "tools/call",
        json!({ "name": "diagnose_gas_heat_pump_aux_draft", "arguments": { "input": input.clone() } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert_eq!(
        assessment["scope"],
        "edition_specific_9_91_9_92_gas_generator_auxiliary_only"
    );
    assert!(assessment["draftSource"]
        .as_str()
        .unwrap()
        .contains("formules 9.91 en 9.92"));
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    assert!(assessment["annualAuxiliaryElectricityKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "month_invalid_or_duplicate" && issue["path"] == "months[0].month"
        }));
    assert!(!assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "month_hours_not_normative" && issue["path"] == "months[0].hours"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["months"][0]["month"] = json!(1);
    input["months"][0]["generatorOutputKwh"] = json!(f64::MAX);
    input["months"].as_array_mut().unwrap().reverse();
    let overflow = server.request(
        3,
        "tools/call",
        json!({ "name": "diagnose_gas_heat_pump_aux_draft", "arguments": { "input": input } }),
    );
    assert_eq!(overflow["isError"], true, "{overflow}");
    let assessment = &overflow["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    assert!(assessment["annualAuxiliaryElectricityKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "auxiliary_overflow"
                && issue["path"] == "months[11].generatorOutputKwh"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(overflow["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn heating_auxiliary_mcp_orders_months_and_refuses_partial_invalid_result() {
    let mut months = (1..=12)
        .map(|month| {
            json!({
                "month": month,
                "generatorInputElectricityKwh": match month {
                    1 => 0.0,
                    7 => 200.0,
                    _ => 100.0,
                }
            })
        })
        .collect::<Vec<_>>();
    months.reverse();
    let mut input = json!({
        "generatorId": "hp-1",
        "generatorSourceReference": "generator schedule",
        "coefficients": {
            "aAnnualKwh": 60.0, "bKw": 0.1, "cDimensionless": 0.5,
            "nominalElectricDriveKw": 2.0, "sourceReference": "measurement record"
        },
        "inputEnergySourceReference": "generator electricity ledger",
        "months": months
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "heating-auxiliary-audit-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let call = |input: &Value| json!({ "name": "diagnose_heating_aux_draft", "arguments": { "input": input } });
    let valid = server.request(2, "tools/call", call(&input));
    assert_eq!(valid["isError"], false, "{valid}");
    let assessment = &valid["structuredContent"];
    assert_eq!(assessment["status"], "input_valid");
    assert_eq!(
        assessment["scope"],
        "edition_specific_equation_9_85_supplied_coefficients_one_individual_generator_only"
    );
    assert!(assessment["draftSource"]
        .as_str()
        .unwrap()
        .contains("NTA 8800:2025+C1:2026"));
    assert_eq!(assessment["annualAuxiliaryElectricityKwh"], 180.0);
    assert_eq!(assessment["monthlyAuxiliaryElectricityKwh"][0]["month"], 1);
    assert_eq!(
        assessment["monthlyAuxiliaryElectricityKwh"][0]["electricityKwh"],
        5.0
    );
    assert_eq!(assessment["monthlyAuxiliaryElectricityKwh"][6]["month"], 7);
    assert_eq!(
        assessment["monthlyAuxiliaryElectricityKwh"][6]["electricityKwh"],
        25.0
    );
    assert_eq!(
        assessment["monthlyAuxiliaryElectricityKwh"][11]["month"],
        12
    );
    assert_eq!(assessment["bengCalculationAvailable"], false);
    assert_eq!(assessment["referenceVerified"], false);
    assert_eq!(
        serde_json::from_str::<Value>(valid["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["coefficients"]["cDimensionless"] = json!(0);
    let refused = server.request(3, "tools/call", call(&input));
    assert_eq!(refused["isError"], true, "{refused}");
    let assessment = &refused["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["monthlyAuxiliaryElectricityKwh"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(assessment["annualAuxiliaryElectricityKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "aux_input_invalid" && issue["path"] == "coefficients.cDimensionless"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(refused["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["coefficients"]["cDimensionless"] = json!(0.5);
    input["coefficients"]["bKw"] = json!(1e20);
    input["months"][11]["generatorInputElectricityKwh"] = json!(1e20);
    let overflow = server.request(4, "tools/call", call(&input));
    assert_eq!(overflow["isError"], true, "{overflow}");
    let assessment = &overflow["structuredContent"];
    assert!(assessment["monthlyAuxiliaryElectricityKwh"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(assessment["annualAuxiliaryElectricityKwh"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "aux_arithmetic_overflow"
                && issue["path"] == "months[11].generatorInputElectricityKwh"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(overflow["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn measured_heating_auxiliary_mcp_separates_consultation_and_edition_sources() {
    let months = (1..=12)
        .map(|month| json!({ "month": month, "generatorInputElectricityKwh": 100.0 }))
        .collect::<Vec<_>>();
    let mut input = json!({
        "generatorId": "hp-1", "generatorSourceReference": "generator schedule",
        "measurements": {
            "standbyElectronicsW": 10.0,
            "deliveryPumpDuringCompressorW": 200.0,
            "deliveryPumpPrePostW": 90.0,
            "pumpPreRunSeconds": 300.0, "pumpPostRunSeconds": 300.0,
            "averageCompressorOnSeconds": 600.0,
            "meanCompressorModulation": 0.5,
            "nominalElectricDriveKw": 2.0,
            "measurementSourceReference": "meter", "timingSourceReference": "cycle"
        },
        "inputEnergySourceReference": "generator electricity ledger", "months": months
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "measured-heating-auxiliary-source-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let call = |input: &Value| json!({ "name": "diagnose_heating_aux_measured_draft", "arguments": { "input": input } });
    let valid = server.request(2, "tools/call", call(&input));
    assert_eq!(valid["isError"], false, "{valid}");
    let assessment = &valid["structuredContent"];
    assert_eq!(assessment["status"], "input_valid");
    assert!(assessment["draftSource"]
        .as_str()
        .unwrap()
        .contains("EPG 2026-consultatieconcept"));
    assert!(assessment["draftSource"]
        .as_str()
        .unwrap()
        .contains("9.86–9.88"));
    assert!(assessment["auxiliary"]["draftSource"]
        .as_str()
        .unwrap()
        .contains("NTA 8800:2025+C1:2026"));
    assert_eq!(
        assessment["auxiliary"]["annualAuxiliaryElectricityKwh"],
        315.6
    );
    assert_eq!(assessment["finalEditionVerified"], false);
    assert_eq!(assessment["bengCalculationAvailable"], false);
    assert_eq!(
        serde_json::from_str::<Value>(valid["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["measurements"]["averageCompressorOnSeconds"] = json!(0);
    let refused = server.request(3, "tools/call", call(&input));
    assert_eq!(refused["isError"], true, "{refused}");
    let assessment = &refused["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["derivedCoefficients"].is_null());
    assert!(assessment["auxiliary"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "aux_input_invalid"
                && issue["path"] == "measurements.averageCompressorOnSeconds"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(refused["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["measurements"]["averageCompressorOnSeconds"] = json!(600);
    input["measurements"]["standbyElectronicsW"] = json!(1e26);
    let overflow = server.request(4, "tools/call", call(&input));
    assert_eq!(overflow["isError"], true, "{overflow}");
    let assessment = &overflow["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["derivedCoefficients"].is_null() && assessment["auxiliary"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "coefficient_arithmetic_overflow"
                && issue["path"] == "measurements.standbyElectronicsW"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(overflow["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    input["measurements"]["standbyElectronicsW"] = json!(10);
    input["measurements"]["pumpPreRunSeconds"] = json!(5e28);
    input["measurements"]["pumpPostRunSeconds"] = json!(5e28);
    let runtime_overflow = server.request(5, "tools/call", call(&input));
    assert_eq!(runtime_overflow["isError"], true, "{runtime_overflow}");
    let assessment = &runtime_overflow["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["derivedCoefficients"].is_null() && assessment["auxiliary"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "coefficient_arithmetic_overflow"
                && issue["path"] == "measurements.pumpPostRunSeconds"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(runtime_overflow["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        *assessment
    );

    input["measurements"]["pumpPreRunSeconds"] = json!(300);
    input["measurements"]["pumpPostRunSeconds"] = json!(300);
    input["measurements"]["averageCompressorOnSeconds"] = json!(1e-27);
    let ratio_overflow = server.request(6, "tools/call", call(&input));
    assert_eq!(ratio_overflow["isError"], true, "{ratio_overflow}");
    let assessment = &ratio_overflow["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["derivedCoefficients"].is_null() && assessment["auxiliary"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "coefficient_arithmetic_overflow"
                && issue["path"] == "measurements.averageCompressorOnSeconds"
        }));
    assert_eq!(
        serde_json::from_str::<Value>(ratio_overflow["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        *assessment
    );
}

#[test]
fn generator_dispatch_mcp_preserves_invalid_month_and_overflow_without_partial_results() {
    let mut node_input = (1..=12)
        .map(|month| json!({"month": month, "energyKwh": 1000.0}))
        .collect::<Vec<_>>();
    node_input[0]["energyKwh"] = json!(-1.0);
    let mut input = json!({
        "nodeInputKwh": node_input,
        "nodeInputReference": "node balance",
        "designContext": "new_build",
        "generators": [
            {"id": "hp", "class": "heat_pump", "classificationReference": "design schedule",
             "nominalThermalPowerKw": 4.5, "powerReference": "plate",
             "priorityEfficiency": 4.0, "efficiencyReference": "COP"},
            {"id": "boiler", "class": "other_boiler", "classificationReference": "design schedule",
             "nominalThermalPowerKw": 5.5, "powerReference": "plate",
             "priorityEfficiency": 0.9, "efficiencyReference": "declaration"}
        ]
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "generator-dispatch-audit-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let response = server.request(
        2,
        "tools/call",
        json!({ "name": "diagnose_generator_dispatch_draft", "arguments": { "input": input.clone() } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "node_input_invalid" && issue["path"] == "nodeInputKwh[0].energyKwh"
        }));
    assert!(!assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["code"] == "months_incomplete"));
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["designContext"] = json!("existing_added_preferred");
    for month in input["nodeInputKwh"].as_array_mut().unwrap() {
        month["energyKwh"] = json!(1e308);
    }
    let response = server.request(
        3,
        "tools/call",
        json!({ "name": "diagnose_generator_dispatch_draft", "arguments": { "input": input.clone() } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| { issue["code"] == "dispatch_overflow" && issue["path"] == "nodeInputKwh" }));
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["designContext"] = json!("existing");
    input["buildingFraction"] = json!(0.5);
    for month in input["nodeInputKwh"].as_array_mut().unwrap() {
        month["energyKwh"] = json!(1000.0);
    }
    let response = server.request(
        4,
        "tools/call",
        json!({ "name": "diagnose_generator_dispatch_draft", "arguments": { "input": input } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "building_fraction_not_applicable"
                && issue["path"] == "buildingFraction"
        }));
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn hybrid_mcp_preserves_nested_auxiliary_audit_path_without_partial_results() {
    let mut input = json!({
        "dispatch": {
            "nodeInputKwh": (1..=12).map(|month| json!({"month": month, "energyKwh": 1000.0})).collect::<Vec<_>>(),
            "nodeInputReference": "node balance", "designContext": "new_build",
            "generators": [
                {"id": "hp", "class": "heat_pump", "classificationReference": "design schedule",
                 "nominalThermalPowerKw": 4.0, "powerReference": "plate", "priorityEfficiency": 4.8,
                 "efficiencyReference": "table"},
                {"id": "boiler", "class": "other_boiler", "classificationReference": "design schedule",
                 "nominalThermalPowerKw": 6.0, "powerReference": "plate", "priorityEfficiency": 0.95,
                 "efficiencyReference": "table 9.25"}
            ]
        },
        "forfait": {"generatorId": "hp", "classificationSourceReference": "source design",
            "scope": "residential_at_most25_kw", "source": "collective15_to20_c", "sink": "hydronic",
            "designSupplyTemperatureC": 35.0, "thermalCapacityKw": 4.0,
            "capacitySourceReference": "plate", "collectiveBuildingInstallation": false,
            "sourceCorrectionFactor": null, "sourceCorrectionReference": null,
            "sourceTemperatureC": 15.0, "sourceTemperatureEvidenceReference": "source meter"},
        "sourceSystem": "collective_groundwater_surface_or_at_least15_c",
        "sourceSystemReference": "source design",
        "boiler": {"generatorId": "boiler", "role": "individual_supplementary",
            "location": "inside_thermal_boundary", "kind": "hr107", "fuel": "natural_gas",
            "averageDesignEmissionTemperatureC": 45.0, "emissionCircuit": "direct",
            "equipmentReference": "boiler plate", "locationReference": "site inspection",
            "temperatureAndCircuitReference": "heating design", "pilotFlamePresent": false},
        "heatPumpAuxiliaryMeasurements": {"generatorId": "hp", "generatorSourceReference": "hp plate",
            "measurements": {"standbyElectronicsW": 10.0, "deliveryPumpDuringCompressorW": 200.0,
                "deliveryPumpPrePostW": 90.0, "pumpPreRunSeconds": 300.0,
                "pumpPostRunSeconds": 300.0, "averageCompressorOnSeconds": 600.0,
                "meanCompressorModulation": 0.5, "nominalElectricDriveKw": 2.0,
                "measurementSourceReference": "", "timingSourceReference": "cycle measurements"}},
        "declaredOperatingLimitsPresent": false
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "hybrid-audit-test", "version": "1"}
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let response = server.request(
        2,
        "tools/call",
        json!({
            "name": "diagnose_hybrid_heat_pump_monthly_draft", "arguments": {"input": input.clone()}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["dispatch"].is_null());
    assert!(assessment["heatPump"].is_null());
    assert!(assessment["boiler"].is_null());
    assert!(assessment["heatPumpAuxiliary"].is_null());
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_required"
                && issue["path"]
                    == "heatPumpAuxiliaryMeasurements.measurements.measurementSourceReference"
        }));
    assert!(!assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["code"] == "heat_pump_auxiliary_invalid"));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["heatPumpAuxiliaryMeasurements"]["measurements"]["measurementSourceReference"] =
        json!("power measurements");
    input["sourceSystemReference"] = json!("");
    let response = server.request(
        3,
        "tools/call",
        json!({
            "name": "diagnose_hybrid_heat_pump_monthly_draft", "arguments": {"input": input.clone()}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "source_required" && issue["path"] == "sourceSystemReference"
        }));
    assert!(!assessment["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| { issue["code"] == "heat_pump_monthly_invalid" }));
    assert!(assessment["dispatch"].is_null());
    assert!(assessment["heatPump"].is_null());
    assert!(assessment["boiler"].is_null());
    assert!(assessment["heatPumpAuxiliary"].is_null());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["sourceSystemReference"] = json!("source design");
    input["dispatch"]["designContext"] = json!("existing_added_preferred");
    input["dispatch"]["buildingFraction"] = json!(0.5);
    let response = server.request(
        4,
        "tools/call",
        json!({
            "name": "diagnose_hybrid_heat_pump_monthly_draft", "arguments": {"input": input.clone()}
        }),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "diagnostic_valid");
    assert_eq!(
        assessment["dispatch"]["monthly"].as_array().unwrap().len(),
        12
    );
    assert!(!assessment["heatPump"].is_null());
    assert!(!assessment["boiler"].is_null());
    assert!(!assessment["heatPumpAuxiliary"].is_null());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
    input["boiler"]["pilotFlamePresent"] = json!(true);
    let response = server.request(
        5,
        "tools/call",
        json!({
            "name": "diagnose_hybrid_heat_pump_monthly_draft", "arguments": {"input": input}
        }),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert!(
        (assessment["boiler"]["monthly"][0]["pilotFlameNaturalGasKwh"]
            .as_f64()
            .unwrap()
            - 695.0 * 744.0 / 8760.0)
            .abs()
            < 1e-9
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn gas_chain_reference_mcp_returns_submitted_basis_and_source_without_verification() {
    let path = format!(
        "{}/../../training-data/nta8800-gas-chain-diagnostic-synthetic.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let case: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "gas-chain-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let response = server.request(
        2,
        "tools/call",
        json!({ "name": "compare_gas_heat_pump_chain_diagnostic", "arguments": { "case": case } }),
    );
    assert_eq!(response["isError"], false, "{response}");
    let comparison = &response["structuredContent"];
    assert_eq!(comparison["status"], "compared_pass");
    assert_eq!(comparison["metrics"].as_array().unwrap().len(), 25);
    assert_eq!(
        comparison["source"]["documentId"],
        case["source"]["documentId"]
    );
    assert_eq!(
        comparison["metrics"][0]["calculationBasis"],
        case["expected"][0]["calculationBasis"]
    );
    assert_eq!(comparison["referenceVerified"], false);
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *comparison
    );
    let mut invalid_case = case.clone();
    invalid_case["input"]["monthly"]["forfait"]["capacityReference"] = json!("");
    let response = server.request(
        3,
        "tools/call",
        json!({ "name": "compare_gas_heat_pump_chain_diagnostic", "arguments": { "case": invalid_case } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let comparison = &response["structuredContent"];
    assert_eq!(comparison["status"], "invalid_case");
    assert!(comparison["issues"].as_array().unwrap().iter().any(|item| {
        item["code"] == "source_required"
            && item["path"] == "input.monthly.forfait.capacityReference"
    }));
    assert!(comparison["metrics"].as_array().unwrap().is_empty());

    let path = format!(
        "{}/../../training-data/nta8800-gas-chain-diagnostic-collective-synthetic.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let collective: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let response = server.request(
        4,
        "tools/call",
        json!({ "name": "compare_gas_heat_pump_chain_diagnostic", "arguments": { "case": collective } }),
    );
    assert_eq!(response["isError"], false, "{response}");
    let comparison = &response["structuredContent"];
    assert_eq!(comparison["status"], "compared_pass");
    assert_eq!(comparison["metrics"].as_array().unwrap().len(), 37);
    assert_eq!(
        comparison["source"]["documentId"],
        collective["source"]["documentId"]
    );
    assert_eq!(
        comparison["metrics"][36]["calculationBasis"],
        collective["expected"][36]["calculationBasis"]
    );
    assert_eq!(comparison["referenceVerified"], false);
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *comparison
    );
}

#[test]
fn gas_chain_mcp_exposes_nested_cop_evidence_path_without_partial_results() {
    let path = format!(
        "{}/../../training-data/nta8800-gas-chain-diagnostic-synthetic.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let case: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut input = case["input"].clone();
    input["monthly"]["forfait"]["capacityReference"] = json!("");
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "gas-chain-audit-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let response = server.request(
        2,
        "tools/call",
        json!({ "name": "diagnose_gas_heat_pump_chain_draft", "arguments": { "input": input } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert_eq!(
        assessment["scope"],
        "edition_specific_gas_9_62_and_9_91_9_92_linked_terms_only"
    );
    assert!(assessment["issues"].as_array().unwrap().iter().any(|item| {
        item["code"] == "source_required" && item["path"] == "monthly.forfait.capacityReference"
    }));
    assert!(assessment["monthly"].as_array().unwrap().is_empty());
    assert!(assessment["annualEquipmentAuxiliaryElectricityKwh"].is_null());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn collective_gas_source_mcp_requires_a_declared_evidence_kind() {
    let path = format!(
        "{}/../../training-data/nta8800-gas-chain-diagnostic-collective-synthetic.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let case: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut input = json!({
        "chain": case["input"],
        "collectiveSourceEvidenceKind": "design_documents",
        "sourceTemperatureClass": "below20_c",
        "sourceTemperatureReference": "synthetic source plan",
        "noQualityDeclarationConfirmed": true,
        "noQualityDeclarationReference": "synthetic register check"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "collective-source-test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let response = server.request(
        2,
        "tools/call",
        json!({ "name": "diagnose_gas_collective_source_draft", "arguments": { "input": input } }),
    );
    assert_eq!(response["isError"], false, "{response}");
    assert_eq!(response["structuredContent"]["status"], "diagnostic_valid");
    assert_eq!(response["structuredContent"]["sourceEnergyCarrier"], "dh");
    assert_eq!(
        response["structuredContent"]["collectiveSourceEvidenceKind"],
        "design_documents"
    );
    assert_eq!(
        response["structuredContent"]["sourceSystemReference"],
        "synthetic collective source plan"
    );
    assert_eq!(
        response["structuredContent"]["sourceTemperatureClass"],
        "below20_c"
    );
    assert_eq!(
        response["structuredContent"]["sourceTemperatureReference"],
        "synthetic source plan"
    );
    assert_eq!(
        response["structuredContent"]["noQualityDeclarationConfirmed"],
        true
    );
    assert_eq!(
        response["structuredContent"]["noQualityDeclarationReference"],
        "synthetic register check"
    );
    assert_eq!(response["structuredContent"]["referenceVerified"], false);
    input["collectiveSourceEvidenceKind"] = Value::Null;
    let response = server.request(
        3,
        "tools/call",
        json!({ "name": "diagnose_gas_collective_source_draft", "arguments": { "input": input } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    assert_eq!(response["structuredContent"]["status"], "invalid");
    assert!(response["structuredContent"]["monthly"]
        .as_array()
        .unwrap()
        .is_empty());
    input["collectiveSourceEvidenceKind"] = json!("design_documents");
    input["chain"]["auxiliary"]["generatorId"] = json!("other-generator");
    let response = server.request(
        4,
        "tools/call",
        json!({ "name": "diagnose_gas_collective_source_draft", "arguments": { "input": input } }),
    );
    assert_eq!(response["isError"], true, "{response}");
    assert!(response["structuredContent"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| {
            issue["code"] == "generator_mismatch" && issue["path"] == "chain.auxiliary.generatorId"
        }));
    assert!(!response["structuredContent"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["code"] == "chain_invalid"));
}

#[test]
fn project_performance_mcp_rejects_nested_heat_pump_series() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let hot_water = &mut project["ntaCalculation"]["hotWater"];
    hot_water["generator"] = json!({
        "kind": "heat_pump_series",
        "heatPumpCount": 2,
        "lastSource": "outdoor_air"
    });
    hot_water["series"] = json!({ "kind": "hotfill_electric_boiler" });
    hot_water["additionalGenerators"] = json!([{
        "generator": { "kind": "electric_boiler" },
        "equipmentReference": "electric boiler"
    }]);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "nested-series-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_heat_pump_series_arrangement_conflict"
                && gap["path"] == "ntaCalculation.hotWater.series"
        }),
        "{assessment}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_calculates_exhaust_air_series_with_ventilation_use() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let hot_water = &mut project["ntaCalculation"]["hotWater"];
    hot_water["generator"] = json!({
        "kind": "heat_pump_series",
        "heatPumpCount": 2,
        "lastSource": "exhaust_air"
    });
    hot_water["exhaustAir"] = json!({
        "ventilationSuitable": true,
        "heatingTimeFraction": []
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "exhaust-series-positive-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_ne!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "calculated_unverified");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"]
        .as_f64()
        .is_some_and(|v| v > 0.0));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_exhaust_air_series_without_ventilation_use() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "heat_pump_series",
        "heatPumpCount": 2,
        "lastSource": "exhaust_air"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "exhaust-series-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_exhaust_air_use_required"
                && gap["path"] == "ntaCalculation.hotWater.exhaustAir"
        }),
        "{assessment}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_multiple_exhaust_air_hot_water_pumps() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let hot_water = &mut project["ntaCalculation"]["hotWater"];
    hot_water["generator"] = json!({
        "kind": "heat_pump_series", "heatPumpCount": 2, "lastSource": "exhaust_air"
    });
    hot_water["exhaustAir"] = json!({
        "ventilationSuitable": true, "heatingTimeFraction": []
    });
    hot_water["additionalGenerators"] = json!([{
        "generator": {
            "kind": "heat_pump_series", "heatPumpCount": 2, "lastSource": "exhaust_air"
        },
        "exhaustAir": {"ventilationSuitable": true, "heatingTimeFraction": []},
        "equipmentReference": "second return-air series"
    }]);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "multiple-exhaust-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({
            "name": "calculate_project_performance", "arguments": {"project": project}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert_eq!(
        assessment["gaps"].as_array().unwrap().len(),
        1,
        "{assessment}"
    );
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_multiple_exhaust_air_pumps_unsupported"
                && gap["path"] == "ntaCalculation.hotWater.additionalGenerators"
        }),
        "{assessment}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_linked_chp_without_heating_chp() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "chp",
        "method1": {
            "kind": "stirling_engine", "fuel": "natural_gas", "location": "heated_space",
            "fullLoad": {"thermalPowerKw": 24.0, "thermalEfficiency": 0.92, "electricEfficiency": 0.04},
            "chpOnly": {"thermalPowerKw": 5.5, "thermalEfficiency": 0.78, "electricEfficiency": 0.14},
            "testReportReference": "synthetic protocol fixture"
        },
        "alsoSpaceHeating": true,
        "equipmentReference": "synthetic CHP"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "combi-chp-audit-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_combi_chp_heating_source_required"
                && gap["path"] == "ntaCalculation.hotWater"
        }),
        "{assessment}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_linked_chp_with_two_heating_units() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "chp",
        "method1": {
            "kind": "stirling_engine", "fuel": "natural_gas", "location": "heated_space",
            "fullLoad": {"thermalPowerKw": 24.0, "thermalEfficiency": 0.92, "electricEfficiency": 0.04},
            "chpOnly": {"thermalPowerKw": 5.5, "thermalEfficiency": 0.78, "electricEfficiency": 0.14},
            "testReportReference": "synthetic protocol fixture"
        },
        "alsoSpaceHeating": true,
        "equipmentReference": "synthetic CHP"
    });
    let heating_chp = json!({
        "kind": "chp",
        "method1": project["ntaCalculation"]["hotWater"]["generator"]["method1"],
        "equipmentReference": "synthetic CHP"
    });
    project["ntaCalculation"]["generator"] = json!({
        "kind": "multiple",
        "generators": [
            {"preference": 1, "nominalPowerKw": 6.0, "generator": heating_chp},
            {"preference": 2, "nominalPowerKw": 6.0, "generator": heating_chp}
        ],
        "sourceReference": "two synthetic heating CHP units"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "combi-chp-audit-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_combi_chp_multiple_heating_units_unsupported"
                && gap["path"] == "ntaCalculation.generator"
        }),
        "{}",
        assessment["gaps"]
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_distinguishes_coupled_chp_product_mismatch() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let product = json!({
        "kind": "stirling_engine", "fuel": "natural_gas", "location": "heated_space",
        "fullLoad": {"thermalPowerKw": 20.0, "auxiliaryPowerKw": 0.10},
        "chpOnly": {"thermalPowerKw": 6.0, "auxiliaryPowerKw": 0.06},
        "standbyAuxiliaryKw": 0.01,
        "testReportReference": "synthetic protocol fixture"
    });
    project["ntaCalculation"]["emission"]["system"] = json!("air_heating");
    project["ntaCalculation"]["emission"]["balancing"] = json!("not_applicable");
    project["ntaCalculation"]["generator"] = json!({
        "kind": "chp", "method1": product, "equipmentReference": "synthetic CHP"
    });
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "chp", "method1": product, "alsoSpaceHeating": true,
        "equipmentReference": "synthetic CHP"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "combi-chp-product-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let positive = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project.clone()}}),
    );
    assert_eq!(positive["isError"], false, "{positive}");
    let assessment = &positive["structuredContent"];
    assert_eq!(assessment["status"], "calculated_unverified");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_number());
    assert_eq!(
        serde_json::from_str::<Value>(positive["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );

    project["ntaCalculation"]["hotWater"]["generator"]["method1"]["standbyLossKw"] = json!(0.2);
    let negative = server.request(
        3,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(negative["isError"], true, "{negative}");
    let assessment = &negative["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_combi_chp_product_mismatch"
                && gap["path"] == "ntaCalculation.hotWater.generator.method1"
        }),
        "{}",
        assessment["gaps"]
    );
    assert_eq!(
        serde_json::from_str::<Value>(negative["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_keeps_coupled_chp_with_supplementary_boiler() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let product = json!({
        "kind": "stirling_engine", "fuel": "natural_gas", "location": "heated_space",
        "fullLoad": {"thermalPowerKw": 20.0, "auxiliaryPowerKw": 0.10},
        "chpOnly": {"thermalPowerKw": 6.0, "auxiliaryPowerKw": 0.06},
        "standbyAuxiliaryKw": 0.01,
        "testReportReference": "synthetic protocol fixture"
    });
    project["ntaCalculation"]["emission"]["system"] = json!("air_heating");
    project["ntaCalculation"]["emission"]["balancing"] = json!("not_applicable");
    let boiler = project["ntaCalculation"]["generator"].clone();
    project["ntaCalculation"]["generator"] = json!({
        "kind": "multiple",
        "generators": [
            {"preference": 1, "nominalPowerKw": 6.0, "generator": {
                "kind": "chp", "method1": product, "equipmentReference": "synthetic CHP"
            }},
            {"preference": 2, "nominalPowerKw": 24.0, "generator": boiler}
        ],
        "sourceReference": "CHP with supplementary boiler"
    });
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "chp", "method1": product, "alsoSpaceHeating": true,
        "equipmentReference": "synthetic CHP"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "combi-chp-boiler-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "calculated_unverified");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_number());
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_separate_exhaust_air_hot_water_systems() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let mut second = project["ntaCalculation"]["hotWater"].clone();
    for system in [&mut project["ntaCalculation"]["hotWater"], &mut second] {
        system["generator"] = json!({
            "kind": "heat_pump_series", "heatPumpCount": 2, "lastSource": "exhaust_air"
        });
        system["exhaustAir"] = json!({
            "ventilationSuitable": true, "heatingTimeFraction": []
        });
    }
    project["ntaCalculation"]["hotWater"]["connectedTaps"] = json!({"bathrooms": 1, "kitchens": 0});
    second["connectedTaps"] = json!({"bathrooms": 0, "kitchens": 1});
    project["ntaCalculation"]["additionalHotWaterSystems"] = json!([second]);

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "separate-exhaust-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({
            "name": "calculate_project_performance", "arguments": {"project": project}
        }),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert_eq!(
        assessment["gaps"].as_array().unwrap().len(),
        1,
        "{assessment}"
    );
    assert_eq!(
        assessment["gaps"][0]["code"],
        "hot_water_multiple_exhaust_air_pumps_unsupported"
    );
    assert_eq!(
        assessment["gaps"][0]["path"],
        "ntaCalculation.additionalHotWaterSystems"
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_keeps_one_exhaust_air_source_across_hot_water_system_order() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    let mut bathroom = project["ntaCalculation"]["hotWater"].clone();
    bathroom["generator"] =
        json!({"kind": "heat_pump_series", "heatPumpCount": 2, "lastSource": "exhaust_air"});
    bathroom["exhaustAir"] = json!({"ventilationSuitable": true, "heatingTimeFraction": []});
    bathroom["connectedTaps"] = json!({"bathrooms": 1, "kitchens": 0});
    bathroom["emission"]["served"] = json!("bathroom_only");
    bathroom["emission"]
        .as_object_mut()
        .unwrap()
        .remove("kitchenLengthM");
    let mut kitchen = project["ntaCalculation"]["hotWater"].clone();
    kitchen["generator"] = json!({"kind": "electric_instantaneous"});
    kitchen["connectedTaps"] = json!({"bathrooms": 0, "kitchens": 1});
    kitchen["emission"]["served"] = json!("kitchen_only");
    kitchen["emission"]
        .as_object_mut()
        .unwrap()
        .remove("bathroomLengthM");

    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "mixed-hot-water-order-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let mut annual = Vec::new();
    for (index, (first, second)) in [(bathroom.clone(), kitchen.clone()), (kitchen, bathroom)]
        .into_iter()
        .enumerate()
    {
        project["ntaCalculation"]["hotWater"] = first;
        project["ntaCalculation"]["additionalHotWaterSystems"] = json!([second]);
        let response = server.request(
            index as u64 + 2,
            "tools/call",
            json!({
                "name": "calculate_project_performance", "arguments": {"project": project.clone()}
            }),
        );
        assert_ne!(response["isError"], true, "{response}");
        let assessment = &response["structuredContent"];
        assert_eq!(
            assessment["status"], "calculated_unverified",
            "{assessment}"
        );
        annual.push(
            assessment["performance"]["annualPrimaryFossilKwh"]
                .as_f64()
                .unwrap(),
        );
        assert_eq!(
            serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap())
                .unwrap(),
            *assessment
        );
    }
    assert!(annual[0] > 0.0);
    assert!((annual[0] - annual[1]).abs() < 1e-9);
}

#[test]
fn project_performance_mcp_rejects_series_with_one_pump() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "heat_pump_series",
        "heatPumpCount": 1,
        "lastSource": "outdoor_air"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "series-count-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_series_heat_pump_count_invalid"
                && gap["path"] == "ntaCalculation.hotWater.generator.heatPumpCount"
        }),
        "{assessment}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_heat_pump_series_without_table_source() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "heat_pump_series",
        "heatPumpCount": 2,
        "lastSource": "ground_or_groundwater_unknown"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "series-source-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    assert!(
        assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "hot_water_heat_pump_series_source_invalid"
                && gap["path"] == "ntaCalculation.hotWater.generator.lastSource"
        }),
        "{}",
        assessment["gaps"]
    );
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_series_without_source_temperature_evidence() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-example-terraced-dwelling.json"
    ))
    .unwrap();
    project["ntaCalculation"]["hotWater"]["generator"] = json!({
        "kind": "heat_pump_series",
        "heatPumpCount": 2,
        "lastSource": "collective20_to40_c"
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "series-temperature-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"]["annualPrimaryFossilKwh"].is_null());
    for (code, field) in [
        (
            "source_temperature_class_mismatch",
            "lastSourceTemperatureC",
        ),
        ("source_required", "lastSourceTemperatureEvidenceReference"),
    ] {
        assert!(
            assessment["gaps"].as_array().unwrap().iter().any(|gap| {
                gap["code"] == code
                    && gap["path"] == format!("ntaCalculation.hotWater.generator.{field}")
            }),
            "{assessment}"
        );
    }
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_preserves_unimplemented_heat_pump_warnings() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    project["ntaHeatPumps"] = json!([{
        "id": "loose-hp", "source": "outdoor_air", "sink": "hydronic",
        "drive": "electric_compression", "reversible": false,
        "hybrid": false, "booster": false,
        "performanceEvidence": {"kind": "normative_default"}
    }]);
    project["heatingSystems"][0]["type"] = json!("heat_pump_air");
    project["heatingSystems"][0]["cop"] = json!(3.0);
    project["heatingSystems"][0]["ntaHeatPump"] = json!({
        "id": "h1", "source": "outdoor_air", "sink": "hydronic",
        "drive": "electric_compression", "reversible": false,
        "hybrid": false, "booster": false,
        "performanceEvidence": {"kind": "controlled_quality_declaration", "reference": "20260001GK"}
    });
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "heat-pump-warning-project-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "calculated_unverified");
    assert!(assessment["performance"].is_object());
    let warnings = assessment["warnings"].as_array().unwrap();
    for (code, path) in [
        ("heat_pump_route_unimplemented", "ntaHeatPumps[0]"),
        (
            "heat_pump_metadata_route_unimplemented",
            "heatingSystems[0].ntaHeatPump",
        ),
        (
            "quality_declaration_registry_record_missing",
            "heatingSystems[0].ntaHeatPump.performanceEvidence.registryRecord",
        ),
    ] {
        assert!(
            warnings
                .iter()
                .any(|warning| { warning["code"] == code && warning["path"] == path }),
            "missing {code} at {path}: {assessment}"
        );
    }
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_withholds_invalid_heat_pump_evidence() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    project["ntaHeatPumps"] = json!([{
        "id": "hp-1", "source": "outdoor_air", "sink": "hydronic",
        "drive": "electric_compression", "reversible": false,
        "hybrid": false, "booster": false,
        "performanceEvidence": {
            "kind": "controlled_quality_declaration", "reference": "20260001GK",
            "registryRecord": {
                "registrationNumber": "20260001GK", "productName": "Example",
                "manufacturer": "Supplier",
                "sourceUrl": "https://bcrg.nl@evidence.example/declaration"
            }
        }
    }]);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "heat-pump-project-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    for (request_id, source_url) in [
        "https://bcrg.nl@evidence.example/declaration",
        "https://bcrg.nl\\@evidence.example/declaration",
        "https://bcrg..nl/declaration",
        "https://bcrg.nl%2eevidence.example/declaration",
    ]
    .into_iter()
    .enumerate()
    {
        project["ntaHeatPumps"][0]["performanceEvidence"]["registryRecord"]["sourceUrl"] =
            json!(source_url);
        let response = server.request(
            request_id as u64 + 2,
            "tools/call",
            json!({"name": "calculate_project_performance", "arguments": {"project": project.clone()}}),
        );
        assert_eq!(response["isError"], true, "{response}");
        let assessment = &response["structuredContent"];
        assert_eq!(assessment["status"], "invalid");
        assert!(assessment["performance"].is_null());
        assert!(assessment["labelData"].is_null());
        assert!(assessment["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["code"] == "quality_declaration_source_url_invalid"
                && gap["path"] == "ntaHeatPumps[0].performanceEvidence.registryRecord.sourceUrl"
        }));
        assert_eq!(
            serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap())
                .unwrap(),
            *assessment
        );
    }
}

#[test]
fn project_performance_mcp_accepts_uppercase_https_declaration_source() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    project["ntaHeatPumps"] = json!([{
        "id": "hp-1", "source": "outdoor_air", "sink": "hydronic",
        "drive": "electric_compression", "reversible": false,
        "hybrid": false, "booster": false,
        "performanceEvidence": {
            "kind": "controlled_quality_declaration", "reference": "20260001GK",
            "registryRecord": {
                "registrationNumber": "20260001GK", "productName": "Example",
                "manufacturer": "Supplier", "sourceUrl": "HTTPS://bcrg.nl/declaration"
            }
        }
    }]);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "heat-pump-source-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], false, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "calculated_unverified");
    assert!(assessment["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| {
            warning["code"] == "heat_pump_route_unimplemented"
                && warning["path"] == "ntaHeatPumps[0]"
        }));
    assert!(!assessment["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|gap| { gap["code"] == "quality_declaration_source_url_invalid" }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_unimplemented_cooling_heat_pump_link() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    project["coolingSystems"] = json!([{
        "id": "cool", "type": "heat_pump_reversible", "ntaHeatPump": {}
    }]);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "cooling-heat-pump-project-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"].is_null());
    assert!(assessment["labelData"].is_null());
    assert!(assessment["gaps"].as_array().unwrap().iter().any(|gap| {
        gap["code"] == "heat_pump_metadata_unsupported_collection"
            && gap["path"] == "coolingSystems[0].ntaHeatPump"
    }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_duplicate_legacy_system_id() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    let duplicate = project["heatingSystems"][0].clone();
    project["heatingSystems"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "duplicate-system-project-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"].is_null());
    assert!(assessment["labelData"].is_null());
    assert!(assessment["gaps"].as_array().unwrap().iter().any(|gap| {
        gap["code"] == "system_id_invalid" && gap["path"] == "heatingSystems[1].id"
    }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_duplicate_heat_pump_served_zone() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    project["ntaHeatPumps"] = json!([{
        "id": "hp-1", "servedZoneIds": ["z1", " z1 "],
        "source": "outdoor_air", "sink": "hydronic",
        "drive": "electric_compression", "reversible": false,
        "hybrid": false, "booster": false,
        "performanceEvidence": {"kind": "normative_default"}
    }]);
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "duplicate-pump-zone-project-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"].is_null());
    assert!(assessment["labelData"].is_null());
    assert!(assessment["gaps"].as_array().unwrap().iter().any(|gap| {
        gap["code"] == "heat_pump_zone_duplicate"
            && gap["path"] == "ntaHeatPumps[0].servedZoneIds[1]"
    }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn project_performance_mcp_rejects_blank_project_name() {
    let mut project: Value = serde_json::from_str(include_str!(
        "../../../training-data/nta8800-project-performance-synthetic.json"
    ))
    .unwrap();
    project["name"] = Value::from("  ");
    let mut server = Server::start();
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "blank-name-project-test", "version": "1"}
        }),
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let response = server.request(
        2,
        "tools/call",
        json!({"name": "calculate_project_performance", "arguments": {"project": project}}),
    );
    assert_eq!(response["isError"], true, "{response}");
    let assessment = &response["structuredContent"];
    assert_eq!(assessment["status"], "invalid");
    assert!(assessment["performance"].is_null());
    assert!(assessment["labelData"].is_null());
    assert!(assessment["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|gap| { gap["code"] == "project_name_required" && gap["path"] == "name" }));
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *assessment
    );
}

#[test]
fn mcp_server_speaks_the_protocol() {
    let mut server = Server::start();
    let init = server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" }
        }),
    );
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["serverInfo"]["name"], "open-energy-studio-nta8800");
    assert!(init["capabilities"]["tools"].is_object());
    assert!(init["capabilities"]["resources"].is_object());
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let tools = server.request(2, "tools/list", json!({}));
    let names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), nta8800_service::operations::operations().len());
    for name in [
        "calculate_project_performance",
        "assess_residential_survey",
        "assess_relabel",
        "get_version",
    ] {
        assert!(names.contains(&name), "{name}");
    }
    let schema = &tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "calculate_project_performance")
        .unwrap()["inputSchema"];
    assert_eq!(schema["required"], json!(["project"]));

    let version = server.request(
        3,
        "tools/call",
        json!({ "name": "get_version", "arguments": {} }),
    );
    assert_eq!(version["isError"], false);
    assert_eq!(
        version["structuredContent"]["kernelVersion"],
        nta8800_core::KERNEL_VERSION
    );

    let performance = server.request(
        4,
        "tools/call",
        json!({ "name": "calculate_project_performance", "arguments": { "project": example_project() } }),
    );
    assert_eq!(performance["isError"], false, "{performance}");
    assert_eq!(
        performance["structuredContent"]["status"],
        "calculated_unverified"
    );
    let text = performance["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        performance["structuredContent"]
    );

    let refused = server.request(
        5,
        "tools/call",
        json!({ "name": "calculate_project_performance", "arguments": {} }),
    );
    assert_eq!(refused["isError"], true);
    assert_eq!(
        refused["structuredContent"]["code"],
        "missing_request_member"
    );
    assert_eq!(refused["structuredContent"]["path"], "project");

    let resources = server.request(6, "resources/list", json!({}));
    let uris: Vec<&str> = resources["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap())
        .collect();
    assert!(uris.contains(&"oes://examples/terraced-dwelling"));
    assert!(uris.contains(&"oes://api/openapi.json"));
    assert!(uris.contains(&"oes://manual/index"));

    let read = server.request(
        7,
        "resources/read",
        json!({ "uri": "oes://kernel/interpretations" }),
    );
    let text = read["contents"][0]["text"].as_str().unwrap();
    let groups: Value = serde_json::from_str(text).unwrap();
    assert!(!groups.as_array().unwrap().is_empty());
}

/// Lines the MCP library would leave unanswered get a JSON-RPC error, and
/// the server keeps answering afterwards: invalid and truncated JSON,
/// nesting deeper than 128 levels, non-object arguments and a line longer
/// than the cap (set to 4096 bytes here; 64 MiB by default).
#[test]
fn mcp_server_answers_malformed_lines() {
    let mut server = Server::start_with(&[("OES_MCP_MAX_LINE_BYTES", "4096")]);
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" }
        }),
    );
    server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    server.send_raw("{bad json");
    let bad = server.next();
    assert_eq!(bad["error"]["code"], -32700, "{bad}");
    assert_eq!(bad["id"], Value::Null);

    server.send_raw(r#"{"jsonrpc":"2.0","id":11,"method":"tools/list""#);
    let truncated = server.next();
    assert_eq!(truncated["error"]["code"], -32700, "{truncated}");
    assert_eq!(truncated["id"], 11);

    let deep = format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"get_version","arguments":{{"a":{}{}}}}}}}"#,
        "[".repeat(200),
        "]".repeat(200)
    );
    server.send_raw(&deep);
    let deep = server.next();
    assert_eq!(deep["error"]["code"], -32600, "{deep}");
    assert_eq!(deep["id"], 10);

    server.send(json!({ "jsonrpc": "2.0", "id": 12, "method": "tools/call",
        "params": { "name": "get_version", "arguments": [1] } }));
    let params = server.next();
    assert_eq!(params["error"]["code"], -32602, "{params}");
    assert_eq!(params["id"], 12);

    server.send_raw(&"x".repeat(5000));
    let long = server.next();
    assert_eq!(long["error"]["code"], -32600, "{long}");

    // Still answering.
    let version = server.request(
        13,
        "tools/call",
        json!({ "name": "get_version", "arguments": {} }),
    );
    assert_eq!(version["isError"], false);
}
