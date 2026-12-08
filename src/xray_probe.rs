use serde_json::{json, Value};
use std::error::Error;

type AppResult<T> = Result<T, Box<dyn Error>>;

/// Ensures a usable API object and local API inbound for the running Xray.
pub(crate) fn ensure_api_configuration(
    documents: &mut Vec<(String, Value)>,
    api_port: u16,
) -> AppResult<()> {
    ensure_api(documents, api_port)
}

fn ensure_api(documents: &mut Vec<(String, Value)>, api_port: u16) -> AppResult<()> {
    // An API key alone is not sufficient: old installations may contain an
    // empty/partial object without a tag, services, inbound, outbound or route.
    let api_index = match documents.iter().position(|(_, value)| value.get("api").is_some()) {
        Some(index) => index,
        None => {
            let mut name = "xkeen-sub-api.json".to_owned();
            let mut suffix = 1usize;
            while documents.iter().any(|(existing, _)| existing == &name) {
                name = format!("xkeen-sub-api-{suffix}.json");
                suffix += 1;
            }
            documents.push((name, json!({"api": {}})));
            documents.len() - 1
        }
    };

    if !documents[api_index].1.get("api").map(Value::is_object).unwrap_or(false) {
        documents[api_index].1.as_object_mut()
            .ok_or("Корень API-конфигурации должен быть JSON-объектом.")?
            .insert("api".to_owned(), json!({}));
    }

    let existing_api_tag = documents[api_index].1["api"].get("tag")
        .and_then(Value::as_str).filter(|tag| !tag.trim().is_empty()).map(str::to_owned);
    let inbound_tags: Vec<String> = documents.iter()
        .filter_map(|(_, doc)| doc.get("inbounds").and_then(Value::as_array))
        .flatten().filter_map(|item| item.get("tag").and_then(Value::as_str))
        .map(str::to_owned).collect();
    let existing_outbound_tags: Vec<String> = documents.iter()
        .filter_map(|(_, doc)| doc.get("outbounds").and_then(Value::as_array))
        .flatten().filter_map(|item| item.get("tag").and_then(Value::as_str))
        .map(str::to_owned).collect();
    let all_tags: Vec<String> = inbound_tags.iter().chain(existing_outbound_tags.iter()).cloned().collect();
    let previous_api_tag = existing_api_tag
        .or_else(|| inbound_tags.iter().find(|tag| tag.as_str() == "api").cloned());
    let preferred_api_tag = previous_api_tag.clone()
        .unwrap_or_else(|| unique_tag("api", &all_tags));
    let api_tag = if documents.iter().any(|(_, doc)| {
        doc.get("outbounds").and_then(Value::as_array).into_iter().flatten().any(|item|
            item.get("tag").and_then(Value::as_str) == Some(preferred_api_tag.as_str())
                && item.get("protocol").and_then(Value::as_str) != Some("freedom"))
    }) {
        unique_tag("xkeen-sub-api", &all_tags)
    } else {
        preferred_api_tag.clone()
    };
    let used_ports = configured_inbound_ports(documents, &api_tag, previous_api_tag.as_deref());
    let effective_api_port = available_config_port(&used_ports, api_port)?;
    documents[api_index].1["api"]["tag"] = Value::String(api_tag.clone());

    let services = documents[api_index].1["api"].get_mut("services")
        .and_then(Value::as_array_mut);
    if services.is_none() {
        documents[api_index].1["api"]["services"] = json!([]);
    }
    let services = documents[api_index].1["api"]["services"].as_array_mut()
        .ok_or("Не удалось подготовить api.services.")?;
    for service in ["RoutingService", "ObservatoryService"] {
        if !services.iter().any(|value| value.as_str() == Some(service)) {
            services.push(Value::String(service.to_owned()));
        }
    }

    let mut api_inbound_found = false;
    for (_, document) in documents.iter_mut() {
        let Some(inbounds) = document.get_mut("inbounds").and_then(Value::as_array_mut) else {
            continue;
        };
        let retained_api = inbounds.iter().find(|inbound| {
            inbound.get("tag").and_then(Value::as_str) == Some(api_tag.as_str())
                || previous_api_tag.as_deref()
                    .map(|tag| inbound.get("tag").and_then(Value::as_str) == Some(tag))
                    .unwrap_or(false)
        }).cloned();

        if let Some(mut inbound) = retained_api {
            if api_inbound_found {
                inbounds.retain(|existing| {
                    existing.get("tag").and_then(Value::as_str) != Some(api_tag.as_str())
                        && !previous_api_tag.as_deref()
                            .map(|tag| existing.get("tag").and_then(Value::as_str) == Some(tag))
                            .unwrap_or(false)
                });
                continue;
            }

            let object = inbound.as_object_mut().ok_or("API inbound должен быть JSON-объектом.")?;
            object.insert("tag".to_owned(), Value::String(api_tag.clone()));
            object.insert("protocol".to_owned(), Value::String("dokodemo-door".to_owned()));
            object.insert("listen".to_owned(), Value::String("127.0.0.1".to_owned()));
            object.insert("settings".to_owned(), json!({"address":"127.0.0.1"}));
            let existing_port = object.get("port").and_then(Value::as_u64)
                .and_then(|port| u16::try_from(port).ok());
            if existing_port.map(|port| used_ports.contains(&port)).unwrap_or(true) {
                object.insert("port".to_owned(), json!(effective_api_port));
            }

            let mut rebuilt = Vec::with_capacity(inbounds.len());
            let mut inserted = false;
            for existing in std::mem::take(inbounds) {
                let is_api = existing.get("tag").and_then(Value::as_str) == Some(api_tag.as_str())
                    || previous_api_tag.as_deref()
                        .map(|tag| existing.get("tag").and_then(Value::as_str) == Some(tag))
                        .unwrap_or(false);
                if is_api {
                    if !inserted {
                        rebuilt.push(inbound.clone());
                        inserted = true;
                    }
                } else {
                    rebuilt.push(existing);
                }
            }
            *inbounds = rebuilt;
            api_inbound_found = true;
        }
    }
    if !api_inbound_found {
                let object = inbound.as_object_mut().ok_or("API inbound должен быть объектом.")?;
                object.insert("tag".to_owned(), Value::String(api_tag.clone()));
                object.insert("protocol".to_owned(), Value::String("dokodemo-door".to_owned()));
                object.insert("settings".to_owned(), json!({"address":"127.0.0.1"}));
                if object.get("listen").and_then(Value::as_str).is_none() {
                    object.insert("listen".to_owned(), Value::String("127.0.0.1".to_owned()));
                }
                let existing_port = object.get("port").and_then(Value::as_u64)
                    .and_then(|port| u16::try_from(port).ok());
                if existing_port.map(|port| used_ports.contains(&port)).unwrap_or(true) {
                    object.insert("port".to_owned(), json!(effective_api_port));
                }
                let mut rebuilt = Vec::with_capacity(inbounds.len());
                for existing in std::mem::take(inbounds) {
                    if existing.get("tag").and_then(Value::as_str) == Some(api_tag.as_str())
                        || previous_api_tag.as_deref().map(|tag| existing.get("tag").and_then(Value::as_str) == Some(tag)).unwrap_or(false) {
                        if !api_inbound_found {
                            rebuilt.push(inbound.clone());
                            api_inbound_found = true;
                        }
                    } else {
                        rebuilt.push(existing);
                    }
                }
                *inbounds = rebuilt;
            } else {
                inbounds.retain(|existing| existing.get("tag").and_then(Value::as_str) != Some(api_tag.as_str())
                    && !previous_api_tag.as_deref().map(|tag| existing.get("tag").and_then(Value::as_str) == Some(tag)).unwrap_or(false));
            }
        } else if isolated {
            inbounds.clear();
        }
    }

    if !api_inbound_found {
        let root = documents[api_index].1.as_object_mut()
            .ok_or("Корень API-конфигурации должен быть объектом.")?;
        if !root.get("inbounds").map(Value::is_array).unwrap_or(false) {
            root.insert("inbounds".to_owned(), json!([]));
        }
        let inbounds = root.get_mut("inbounds").and_then(Value::as_array_mut)
            .ok_or("Не удалось подготовить массив inbounds.")?;
        inbounds.push(json!({
            "tag": api_tag,
            "listen": "127.0.0.1",
            "port": effective_api_port,
            "protocol": "dokodemo-door",
            "settings": {"address":"127.0.0.1"}
        }));
    }

    // The API inbound must be routed to a freedom outbound. Do not overwrite
    // unrelated outbounds or routing rules from a user's existing config.
    let api_outbound_tag = api_tag.clone();
    if !documents.iter().any(|(_, doc)| {
        doc.get("outbounds").and_then(Value::as_array).into_iter().flatten().any(|item|
            item.get("tag").and_then(Value::as_str) == Some(api_outbound_tag.as_str())
                && item.get("protocol").and_then(Value::as_str) == Some("freedom"))
    }) {
        let root = documents[api_index].1.as_object_mut()
            .ok_or("Корень API-конфигурации должен быть объектом.")?;
        if !root.get("outbounds").map(Value::is_array).unwrap_or(false) {
            root.insert("outbounds".to_owned(), json!([]));
        }
        root.get_mut("outbounds").and_then(Value::as_array_mut)
            .ok_or("Не удалось подготовить массив outbounds.")?
            .push(json!({"tag":api_outbound_tag,"protocol":"freedom"}));
    }

    let mut route_found = false;
    for (_, document) in documents.iter_mut() {
        if let Some(rules) = document.get_mut("routing").and_then(|routing| routing.get_mut("rules")).and_then(Value::as_array_mut) {
            if rules.iter().any(|rule| {
                rule.get("inboundTag").and_then(Value::as_array).map(|tags|
                    tags.iter().any(|tag| tag.as_str() == Some(api_tag.as_str()))).unwrap_or(false)
                    && rule.get("outboundTag").and_then(Value::as_str) == Some(api_tag.as_str())
            }) {
                route_found = true;
                break;
            }
        }
    }
    if !route_found {
        let root = documents[api_index].1.as_object_mut()
            .ok_or("Корень API-конфигурации должен быть объектом.")?;
        if !root.get("routing").map(Value::is_object).unwrap_or(false) {
            root.insert("routing".to_owned(), json!({}));
        }
        let routing = root.get_mut("routing").and_then(Value::as_object_mut)
            .ok_or("Не удалось подготовить объект routing.")?;
        if !routing.get("rules").map(Value::is_array).unwrap_or(false) {
            routing.insert("rules".to_owned(), json!([]));
        }
        routing.get_mut("rules").and_then(Value::as_array_mut)
            .ok_or("Не удалось подготовить массив routing.rules.")?
            .insert(0, json!({
                "type":"field",
                "inboundTag":[api_tag],
                "outboundTag":api_tag
            }));
    }

    Ok(())
}

fn configured_inbound_ports(documents: &[(String, Value)], api_tag: &str, previous_api_tag: Option<&str>) -> std::collections::BTreeSet<u16> {
    documents.iter()
        .filter_map(|(_, doc)| doc.get("inbounds").and_then(Value::as_array))
        .flatten()
        .filter(|inbound| {
            let tag = inbound.get("tag").and_then(Value::as_str);
            tag != Some(api_tag) && tag != previous_api_tag
        })
        .filter_map(|inbound| inbound.get("port").and_then(Value::as_u64))
        .filter_map(|port| u16::try_from(port).ok())
        .collect()
}

fn available_config_port(used: &std::collections::BTreeSet<u16>, preferred: u16) -> AppResult<u16> {
    if !used.contains(&preferred) {
        return Ok(preferred);
    }
    (10085..=20000).find(|port| !used.contains(port))
        .ok_or_else(|| "Не удалось подобрать свободный порт для API Xray в диапазоне 10085–20000.".into())
}

fn unique_tag(base: &str, existing: &[String]) -> String {
    if !existing.iter().any(|tag| tag == base) {
        return base.to_owned();
    }
    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.iter().any(|tag| tag == &candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod api_tests {
    use super::ensure_api;
    use serde_json::{json, Value};

    #[test]
    fn creates_complete_api_for_legacy_configuration_without_api() {
        let mut docs = vec![(
            "04_outbounds.json".to_owned(),
            json!({"outbounds":[{"tag":"node","protocol":"vless"}]}),
        ), (
            "05_routing.json".to_owned(),
            json!({"routing":{"rules":[]}}),
        )];

        ensure_api(&mut docs, 10085).unwrap();

        let api_doc = docs.iter().find(|(_, value)| value.get("api").is_some()).unwrap();
        let tag = api_doc.1["api"]["tag"].as_str().unwrap();
        assert_eq!(api_doc.1["api"]["services"], json!(["RoutingService","StatsService"]));
        assert!(docs.iter().any(|(_, value)| value.get("inbounds").and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item["tag"] == tag && item["port"] == 10085))
            .unwrap_or(false)));
        assert!(docs.iter().any(|(_, value)| value.get("outbounds").and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item["tag"] == tag && item["protocol"] == "freedom"))
            .unwrap_or(false)));
        assert!(docs.iter().any(|(_, value)| value.get("routing").and_then(|r| r.get("rules")).and_then(Value::as_array)
            .map(|rules| rules.iter().any(|rule| rule["inboundTag"][0] == tag))
            .unwrap_or(false)));
    }

    #[test]
    fn repairs_partial_api_and_preserves_existing_services_and_inbounds() {
        let mut docs = vec![(
            "00_api.json".to_owned(),
            json!({
                "api": {"services":["StatsService"]},
                "inbounds":[
                    {"tag":"api","listen":"127.0.0.1","port":10086,"protocol":"dokodemo-door","settings":{"address":"127.0.0.1"}},
                    {"tag":"socks-in","port":1080,"protocol":"socks"}
                ]
            }),
        ), (
            "04_outbounds.json".to_owned(),
            json!({"outbounds":[{"tag":"api","protocol":"freedom"}]}),
        ), (
            "05_routing.json".to_owned(),
            json!({"routing":{"rules":[]}}),
        )];

        ensure_api(&mut docs, 10085, false).unwrap();

        assert_eq!(docs[0].1["api"]["tag"], "api");
        assert_eq!(docs[0].1["api"]["services"], json!(["StatsService","RoutingService"]));
        assert_eq!(docs[0].1["inbounds"].as_array().unwrap().len(), 2);
        assert_eq!(docs[0].1["inbounds"][0]["port"], 10086);
        assert_eq!(docs[0].1["inbounds"][1]["tag"], "socks-in");
    }

    #[test]
    fn avoids_existing_non_api_outbound_tag_collision() {
        let mut docs = vec![(
            "04_outbounds.json".to_owned(),
            json!({"outbounds":[
                {"tag":"api","protocol":"vless"},
                {"tag":"node","protocol":"vless"}
            ]}),
        ), (
            "05_routing.json".to_owned(),
            json!({"routing":{"rules":[]}}),
        )];

        ensure_api(&mut docs, 10085, false).unwrap();

        let api_doc = docs.iter().find(|(_, value)| value.get("api").is_some()).unwrap();
        let tag = api_doc.1["api"]["tag"].as_str().unwrap();
        assert_ne!(tag, "api");
        assert!(docs.iter().any(|(_, value)| value.get("outbounds").and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item["tag"] == tag && item["protocol"] == "freedom"))
            .unwrap_or(false)));
        assert!(docs.iter().any(|(_, value)| value.get("inbounds").and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item["tag"] == tag))
            .unwrap_or(false)));
    }

}
