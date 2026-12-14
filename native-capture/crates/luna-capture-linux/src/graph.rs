//! Знімок графа PipeWire (вузли й зв'язки) — потрібен, щоб **довести**, що
//! аудіопотік підключено до монітора пристрою виведення, а не до мікрофона.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use luna_capture_api::{CaptureError, Result};
use pipewire as pw;
use pw::spa::param::ParamType;
use pw::spa::pod::{Value, deserialize::PodDeserializer};
use pw::{context::ContextRc, core::CoreRc, main_loop::MainLoopRc, node::Node, types::ObjectType};

/// Затримка шляху «вхід sink → пристрій» (`SPA_PARAM_Latency`, напрямок Input).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct SinkLatency {
    pub max_ns: i64,
    pub max_quantum: f32,
    pub max_rate: i32,
}

impl SinkLatency {
    /// Повна затримка за поточного розміру циклу графа.
    pub fn total_ns(&self, quantum_frames: u32, rate: u32) -> i64 {
        let rate = rate.max(1) as f64;
        self.max_ns
            + (self.max_quantum as f64 * quantum_frames as f64 / rate * 1e9) as i64
            + (self.max_rate as f64 / rate * 1e9) as i64
    }
}

pub(crate) fn parse_latency(bytes: &[u8]) -> Option<SinkLatency> {
    let (_, Value::Object(obj)) = PodDeserializer::deserialize_any_from(bytes).ok()? else {
        return None;
    };
    let (mut l, mut input) = (SinkLatency::default(), false);
    for p in obj.properties {
        match (p.key, p.value) {
            (1, Value::Id(id)) => input = id.0 == 0,
            (3, Value::Float(f)) => l.max_quantum = f,
            (5, Value::Int(i)) => l.max_rate = i,
            (7, Value::Long(n)) => l.max_ns = n,
            _ => {}
        }
    }
    input.then_some(l)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct NodeMeta {
    pub class: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Default)]
pub(crate) struct Graph {
    pub nodes: HashMap<u32, NodeMeta>,
    /// link id -> (output node, input node)
    pub links: HashMap<u32, (u32, u32)>,
    /// Затримка виведення для вузлів `Audio/Sink`.
    pub sink_latency: HashMap<u32, SinkLatency>,
}

impl Graph {
    pub fn sink_count(&self) -> usize {
        self.nodes
            .values()
            .filter(|n| n.class == "Audio/Sink")
            .count()
    }

    /// Вузли, з яких дані течуть у `input_node`.
    pub fn producers_of(&self, input_node: u32) -> Vec<(u32, NodeMeta)> {
        self.links
            .values()
            .filter(|(_, i)| *i == input_node)
            .filter_map(|(o, _)| self.nodes.get(o).map(|n| (*o, n.clone())))
            .collect()
    }
}

/// Жива підписка на реєстр. Тримайте, поки потрібен актуальний граф.
pub(crate) struct GraphWatcher {
    pub graph: Rc<RefCell<Graph>>,
    _registry: pw::registry::RegistryRc,
    _listener: pw::registry::Listener,
    _sinks: Rc<RefCell<Vec<(Node, pw::node::NodeListener)>>>,
}

impl GraphWatcher {
    pub fn new(core: &CoreRc) -> Result<Self> {
        let registry = core.get_registry_rc().map_err(be)?;
        let graph = Rc::new(RefCell::new(Graph::default()));
        let g_add = graph.clone();
        let g_rm = graph.clone();
        let sinks: Rc<RefCell<Vec<(Node, pw::node::NodeListener)>>> = Rc::default();
        let (sinks_add, reg_weak) = (sinks.clone(), registry.downgrade());
        let listener = registry
            .add_listener_local()
            .global(move |obj| {
                let Some(props) = obj.props else { return };
                match obj.type_ {
                    ObjectType::Node => {
                        if props.get("media.class") == Some("Audio/Sink")
                            && let Some(reg) = reg_weak.upgrade()
                            && let Ok(node) = reg.bind::<Node, _>(obj)
                        {
                            // Стежимо за затримкою виведення: у Bluetooth вона змінюється.
                            let (g, id) = (g_add.clone(), obj.id);
                            let l = node
                                .add_listener_local()
                                .param(move |_, pid, _, _, pod| {
                                    if pid != ParamType::Latency {
                                        return;
                                    }
                                    if let Some(lat) = pod.and_then(|p| parse_latency(p.as_bytes()))
                                    {
                                        g.borrow_mut().sink_latency.insert(id, lat);
                                    }
                                })
                                .register();
                            node.subscribe_params(&[ParamType::Latency]);
                            sinks_add.borrow_mut().push((node, l));
                        }
                        g_add.borrow_mut().nodes.insert(
                            obj.id,
                            NodeMeta {
                                class: props.get("media.class").unwrap_or("").to_string(),
                                name: props.get("node.name").unwrap_or("").to_string(),
                                description: props
                                    .get("node.description")
                                    .or_else(|| props.get("node.nick"))
                                    .unwrap_or("")
                                    .to_string(),
                            },
                        );
                    }
                    ObjectType::Link => {
                        let o = props.get("link.output.node").and_then(|v| v.parse().ok());
                        let i = props.get("link.input.node").and_then(|v| v.parse().ok());
                        if let (Some(o), Some(i)) = (o, i) {
                            g_add.borrow_mut().links.insert(obj.id, (o, i));
                        }
                    }
                    _ => {}
                }
            })
            .global_remove(move |id| {
                let mut g = g_rm.borrow_mut();
                g.nodes.remove(&id);
                g.links.remove(&id);
                g.sink_latency.remove(&id);
            })
            .register();
        Ok(Self {
            graph,
            _registry: registry,
            _listener: listener,
            _sinks: sinks,
        })
    }
}

/// Проганяє цикл, доки сервер не відповість на `sync` (усі події реєстру
/// до цієї точки вже оброблено).
pub(crate) fn roundtrip(main_loop: &MainLoopRc, core: &CoreRc, timeout: Duration) -> Result<()> {
    let done = Rc::new(Cell::new(false));
    let d = done.clone();
    let pending = core.sync(0).map_err(be)?;
    let _l = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                d.set(true);
            }
        })
        .register();
    let deadline = Instant::now() + timeout;
    let lp = main_loop.loop_();
    while !done.get() {
        if Instant::now() > deadline {
            return Err(CaptureError::ServiceUnavailable(
                "PipeWire не відповів на sync".into(),
            ));
        }
        lp.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
    }
    Ok(())
}

pub(crate) fn connect_default() -> Result<(MainLoopRc, ContextRc, CoreRc)> {
    pw::init();
    let ml = MainLoopRc::new(None).map_err(be)?;
    let ctx = ContextRc::new(&ml, None).map_err(be)?;
    let core = ctx.connect_rc(None).map_err(|e| {
        CaptureError::ServiceUnavailable(format!("не вдалося підключитися до PipeWire: {e}"))
    })?;
    Ok((ml, ctx, core))
}

pub(crate) fn be(e: impl std::fmt::Display) -> CaptureError {
    CaptureError::Backend(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw::spa::pod::{Object, Property, serialize::PodSerializer};
    use pw::spa::utils::{Id, SpaTypes};

    fn latency_pod(direction: u32, quantum: f32, rate: i32, ns: i64) -> Vec<u8> {
        let obj = Object {
            type_: SpaTypes::ObjectParamLatency.as_raw(),
            id: ParamType::Latency.as_raw(),
            properties: vec![
                Property::new(1, Value::Id(Id(direction))),
                Property::new(2, Value::Float(quantum)),
                Property::new(3, Value::Float(quantum)),
                Property::new(4, Value::Int(rate)),
                Property::new(5, Value::Int(rate)),
                Property::new(6, Value::Long(ns)),
                Property::new(7, Value::Long(ns)),
            ],
        };
        PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
            .unwrap()
            .0
            .into_inner()
    }

    #[test]
    fn parses_bluetooth_style_latency() {
        let l = parse_latency(&latency_pod(0, 0.0, 0, 213_999_999)).unwrap();
        assert_eq!(l.max_ns, 213_999_999);
        assert_eq!(l.total_ns(512, 48_000), 213_999_999);
    }

    #[test]
    fn adds_quantum_part() {
        let l = parse_latency(&latency_pod(0, 1.0, 0, 0)).unwrap();
        // один квант 512 кадрів @ 48 кГц = 10,666… мс
        assert_eq!(l.total_ns(512, 48_000), 10_666_666);
    }

    #[test]
    fn ignores_output_direction() {
        assert!(parse_latency(&latency_pod(1, 0.0, 0, 5)).is_none());
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_latency(&[1, 2, 3]).is_none());
    }
}
