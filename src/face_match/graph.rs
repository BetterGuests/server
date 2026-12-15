use std::collections::HashMap;

use tokio_util::sync::CancellationToken;

use super::Error;
use super::onnx::Weights;
use super::ops::{Tensor, apply};

#[derive(Debug, Default)]
pub(super) struct Attribute {
    pub number: f32,
    pub integer: i64,
    pub text: String,
    pub list: Vec<i64>,
}

#[derive(Debug, Default)]
pub(super) struct Node {
    pub operator: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub attributes: HashMap<String, Attribute>,
}

#[derive(Debug, Default)]
pub(super) struct Graph {
    pub nodes: Vec<Node>,
    pub weights: Weights,
    pub integers: Weights,
    pub outputs: Vec<String>,
}

impl Graph {
    pub(super) fn run(
        &self,
        input_name: &str,
        input: &Tensor,
        cancel: &CancellationToken,
    ) -> Result<HashMap<String, Tensor>, Error> {
        let mut remaining_uses: HashMap<&str, usize> = HashMap::new();
        let used = self.nodes.iter().flat_map(|step| &step.inputs);
        for name in used.chain(&self.outputs) {
            *remaining_uses.entry(name).or_default() += 1;
        }
        let mut values: HashMap<&str, Tensor> = HashMap::from([(input_name, input.clone())]);
        for step in &self.nodes {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let arguments = self.arguments_for(step, &values)?;
            let result = apply(step, &arguments).map_err(|source| Error::Operator {
                operator: step.operator.clone(),
                source: Box::new(source),
            })?;
            let output = step.outputs.first().ok_or(Error::ModelFormat)?;
            values.insert(output, result);
            for name in &step.inputs {
                if let Some(uses) = remaining_uses.get_mut(name.as_str()) {
                    *uses = uses.saturating_sub(1);
                    if *uses == 0 {
                        values.remove(name.as_str());
                    }
                }
            }
        }
        self.outputs
            .iter()
            .map(|name| {
                let value = values
                    .get(name.as_str())
                    .ok_or_else(|| Error::ModelContent(format!("missing output {name:?}")))?;
                Ok((name.clone(), value.clone()))
            })
            .collect()
    }

    fn arguments_for<'a>(
        &'a self,
        step: &Node,
        values: &'a HashMap<&str, Tensor>,
    ) -> Result<Vec<&'a Tensor>, Error> {
        step.inputs
            .iter()
            .map(|name| {
                values
                    .get(name.as_str())
                    .or_else(|| self.weights.get(name))
                    .or_else(|| self.integers.get(name))
                    .ok_or_else(|| Error::ModelContent(format!("missing input {name:?}")))
            })
            .collect()
    }
}
