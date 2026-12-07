use std::sync::Arc;
use std::thread;

use zeroize::Zeroize;

use super::Error;
use super::graph::Node;

#[derive(Debug, Clone)]
pub(super) struct Tensor {
    pub shape: Vec<usize>,
    pub data: Arc<Vec<f32>>,
}

impl Tensor {
    pub(super) fn new(shape: Vec<usize>, data: Vec<f32>) -> Self {
        Self {
            shape,
            data: Arc::new(data),
        }
    }

    pub(super) fn erase(mut self) {
        if let Some(data) = Arc::get_mut(&mut self.data) {
            data.zeroize();
        }
    }
}

pub(super) fn apply(step: &Node, arguments: &[&Tensor]) -> Result<Tensor, Error> {
    match (step.operator.as_str(), arguments) {
        ("Add", &[left, right, ..]) => combine(left, right, |a, b| a + b),
        ("Sub", &[left, right, ..]) => combine(left, right, |a, b| a - b),
        ("Mul", &[left, right, ..]) => combine(left, right, |a, b| a * b),
        ("BatchNormalization", &[input, scale, shift, mean, variance, ..]) => {
            batch_normalization(step, input, [scale, shift, mean, variance])
        }
        ("Conv", &[input, weights, ref rest @ ..]) => {
            convolution(step, input, weights, rest.first().copied())
        }
        ("Dropout", &[input, ..]) => Ok(input.clone()),
        ("Flatten", &[input, ..]) => flatten(input),
        ("Gemm", &[left, right, ref rest @ ..]) => {
            matrix_product(step, left, right, rest.first().copied())
        }
        ("MaxPool", &[input, ..]) => max_pool(step, input),
        ("PRelu", &[input, slopes, ..]) => parametric_relu(input, slopes),
        ("Relu", &[input, ..]) => Ok(elementwise(
            input,
            |_, value| {
                if value < 0.0 { 0.0 } else { value }
            },
        )),
        ("Reshape", &[input, wanted, ..]) => reshape(input, wanted),
        ("Resize", &[input, _, scales, ..]) => resize_nearest(step, input, scales),
        ("Sigmoid", &[input, ..]) => Ok(elementwise(input, |_, value| {
            (1.0 / (1.0 + (-f64::from(value)).exp())) as f32
        })),
        ("Transpose", &[input, ..]) => transpose(step, input),
        _ => Err(Error::ModelContent("operator or argument count".to_owned())),
    }
}

fn integer(step: &Node, name: &str) -> i64 {
    step.attributes.get(name).map_or(0, |value| value.integer)
}

fn list<'a>(step: &'a Node, name: &str) -> &'a [i64] {
    step.attributes
        .get(name)
        .map_or(&[], |value| value.list.as_slice())
}

fn text<'a>(step: &'a Node, name: &str) -> &'a str {
    step.attributes
        .get(name)
        .map_or("", |value| value.text.as_str())
}

fn parallel_chunks(target: &mut [f32], size: usize, work: impl Fn(usize, &mut [f32]) + Sync) {
    if size == 0 {
        return;
    }
    let count = target.len() / size;
    let available = thread::available_parallelism().map_or(1, |cores| cores.get());
    let workers = available.min(count);
    if workers <= 1 {
        for (index, chunk) in target.chunks_mut(size).enumerate() {
            work(index, chunk);
        }
        return;
    }
    let mut shares: Vec<Vec<(usize, &mut [f32])>> = (0..workers).map(|_| Vec::new()).collect();
    for (index, chunk) in target.chunks_mut(size).enumerate() {
        shares[index % workers].push((index, chunk));
    }
    let work = &work;
    thread::scope(|scope| {
        for share in shares {
            scope.spawn(move || {
                for (index, chunk) in share {
                    work(index, chunk);
                }
            });
        }
    });
}

fn add_scaled(target: &mut [f32], source: &[f32], weight: f32) {
    let source = &source[..target.len()];
    for (sum, value) in target.iter_mut().zip(source) {
        *sum += weight * value;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    kernel_height: usize,
    kernel_width: usize,
    stride_y: usize,
    stride_x: usize,
    pad_top: usize,
    pad_left: usize,
    pad_bottom: usize,
    pad_right: usize,
}

const POINTWISE: Window = Window {
    kernel_height: 1,
    kernel_width: 1,
    stride_y: 1,
    stride_x: 1,
    pad_top: 0,
    pad_left: 0,
    pad_bottom: 0,
    pad_right: 0,
};

struct Plane {
    height: usize,
    width: usize,
}

impl Window {
    fn of(step: &Node, kernel_height: usize, kernel_width: usize) -> Result<Self, Error> {
        let positive = |value: i64| usize::try_from(value).map_err(|_| Error::Shape);
        let mut view = Window {
            kernel_height,
            kernel_width,
            ..POINTWISE
        };
        if let &[along_y, along_x] = list(step, "strides") {
            view.stride_y = positive(along_y)?;
            view.stride_x = positive(along_x)?;
        }
        if let &[top, left, bottom, right] = list(step, "pads") {
            view.pad_top = positive(top)?;
            view.pad_left = positive(left)?;
            view.pad_bottom = positive(bottom)?;
            view.pad_right = positive(right)?;
        }
        if list(step, "dilations")
            .iter()
            .any(|&dilation| dilation != 1)
        {
            return Err(Error::ModelContent("dilation".to_owned()));
        }
        if view.stride_y < 1 || view.stride_x < 1 || kernel_height < 1 || kernel_width < 1 {
            return Err(Error::Shape);
        }
        Ok(view)
    }

    fn output_size(&self, input: &Plane) -> Result<Plane, Error> {
        let length = |size: usize, before: usize, after: usize, kernel: usize, stride: usize| {
            (size + before + after)
                .checked_sub(kernel)
                .map(|span| span / stride + 1)
                .ok_or(Error::Shape)
        };
        Ok(Plane {
            height: length(
                input.height,
                self.pad_top,
                self.pad_bottom,
                self.kernel_height,
                self.stride_y,
            )?,
            width: length(
                input.width,
                self.pad_left,
                self.pad_right,
                self.kernel_width,
                self.stride_x,
            )?,
        })
    }

    fn accumulate(
        &self,
        target: &mut [f32],
        source: &[f32],
        weight: f32,
        (ky, kx): (usize, usize),
        input: &Plane,
        output: &Plane,
    ) {
        let offset_y = ky as isize - self.pad_top as isize;
        let offset_x = kx as isize - self.pad_left as isize;
        let (first_y, end_y) =
            positions_inside(input.height, output.height, self.stride_y, offset_y);
        let (first_x, end_x) = positions_inside(input.width, output.width, self.stride_x, offset_x);
        if first_x >= end_x {
            return;
        }
        for y in first_y..end_y {
            let source_row = (y * self.stride_y).wrapping_add_signed(offset_y) * input.width;
            let row = &mut target[y * output.width + first_x..y * output.width + end_x];
            let start = source_row + (first_x * self.stride_x).wrapping_add_signed(offset_x);
            if self.stride_x == 1 {
                add_scaled(row, &source[start..], weight);
                continue;
            }
            for (x, sum) in row.iter_mut().enumerate() {
                *sum += weight * source[start + x * self.stride_x];
            }
        }
    }
}

fn positions_inside(
    input_length: usize,
    output_length: usize,
    stride: usize,
    offset: isize,
) -> (usize, usize) {
    let first = if offset < 0 {
        offset.unsigned_abs().div_ceil(stride)
    } else {
        0
    };
    let end = (input_length as isize - 1 - offset)
        .try_into()
        .map_or(0, |reach: usize| reach / stride + 1);
    (first, end.min(output_length))
}

fn single_batch(shape: &[usize]) -> Result<(usize, Plane), Error> {
    match shape {
        &[1, channels, height, width] => Ok((channels, Plane { height, width })),
        _ => Err(Error::Shape),
    }
}

fn convolution(
    step: &Node,
    input: &Tensor,
    weights: &Tensor,
    bias: Option<&Tensor>,
) -> Result<Tensor, Error> {
    let (channels, size) = single_batch(&input.shape)?;
    let &[out_channels, group_channels, kernel_height, kernel_width] = weights.shape.as_slice()
    else {
        return Err(Error::Shape);
    };
    let groups = usize::try_from(integer(step, "group")).unwrap_or(0).max(1);
    if group_channels.checked_mul(groups) != Some(channels) || !out_channels.is_multiple_of(groups)
    {
        return Err(Error::Shape);
    }
    let view = Window::of(step, kernel_height, kernel_width)?;
    let out = view.output_size(&size)?;
    let bias = bias.map(|bias| bias.data.as_slice());
    if bias.is_some_and(|bias| bias.len() != out_channels) {
        return Err(Error::Shape);
    }
    let span = out.height * out.width;
    let input_span = size.height * size.width;
    let mut output = vec![0.0f32; out_channels * span];
    let pointwise = view == POINTWISE;
    let out_per_group = out_channels / groups;
    parallel_chunks(&mut output, span, |channel, target| {
        if let Some(bias) = bias {
            target.fill(bias[channel]);
        }
        let first_input = channel / out_per_group * group_channels;
        let kernel = &weights.data[channel * group_channels * kernel_height * kernel_width..];
        for local in 0..group_channels {
            let plane = &input.data[(first_input + local) * input_span..][..input_span];
            if pointwise {
                add_scaled(target, plane, kernel[local]);
                continue;
            }
            for ky in 0..kernel_height {
                for kx in 0..kernel_width {
                    let weight = kernel[(local * kernel_height + ky) * kernel_width + kx];
                    view.accumulate(target, plane, weight, (ky, kx), &size, &out);
                }
            }
        }
    });
    Ok(Tensor::new(
        vec![1, out_channels, out.height, out.width],
        output,
    ))
}

fn max_pool(step: &Node, input: &Tensor) -> Result<Tensor, Error> {
    let (channels, size) = single_batch(&input.shape)?;
    let &[kernel_height, kernel_width] = list(step, "kernel_shape") else {
        return Err(Error::Shape);
    };
    if integer(step, "ceil_mode") != 0 {
        return Err(Error::Shape);
    }
    let view = Window::of(
        step,
        usize::try_from(kernel_height).map_err(|_| Error::Shape)?,
        usize::try_from(kernel_width).map_err(|_| Error::Shape)?,
    )?;
    let out = view.output_size(&size)?;
    let span = out.height * out.width;
    let mut output = vec![0.0f32; channels * span];
    parallel_chunks(&mut output, span, |channel, target| {
        let plane = &input.data[channel * size.height * size.width..];
        for (position, best_so_far) in target.iter_mut().enumerate() {
            let (y, x) = (position / out.width, position % out.width);
            let mut best = f32::NEG_INFINITY;
            for ky in 0..view.kernel_height {
                for kx in 0..view.kernel_width {
                    let row = (y * view.stride_y + ky).checked_sub(view.pad_top);
                    let column = (x * view.stride_x + kx).checked_sub(view.pad_left);
                    if let (Some(row), Some(column)) = (row, column)
                        && row < size.height
                        && column < size.width
                    {
                        best = best.max(plane[row * size.width + column]);
                    }
                }
            }
            *best_so_far = best;
        }
    });
    Ok(Tensor::new(
        vec![1, channels, out.height, out.width],
        output,
    ))
}

fn per_channel(input: &Tensor) -> Result<(usize, usize), Error> {
    match input.shape.as_slice() {
        &[1, channels, ..] if channels >= 1 => Ok((channels, input.data.len() / channels)),
        _ => Err(Error::Shape),
    }
}

fn batch_normalization(
    step: &Node,
    input: &Tensor,
    parameters: [&Tensor; 4],
) -> Result<Tensor, Error> {
    let (channels, span) = per_channel(input)?;
    if parameters
        .iter()
        .any(|parameter| parameter.data.len() != channels)
    {
        return Err(Error::Shape);
    }
    let [scale, shift, mean, variance] = parameters;
    let epsilon = f64::from(
        step.attributes
            .get("epsilon")
            .map_or(0.0, |value| value.number),
    );
    let mut output = vec![0.0f32; input.data.len()];
    for channel in 0..channels {
        let factor = (f64::from(scale.data[channel])
            / (f64::from(variance.data[channel]) + epsilon).sqrt()) as f32;
        let offset = shift.data[channel] - mean.data[channel] * factor;
        let range = channel * span..(channel + 1) * span;
        for (to, from) in output[range.clone()].iter_mut().zip(&input.data[range]) {
            *to = from * factor + offset;
        }
    }
    Ok(Tensor::new(input.shape.clone(), output))
}

fn parametric_relu(input: &Tensor, slopes: &Tensor) -> Result<Tensor, Error> {
    let (channels, span) = per_channel(input)?;
    if slopes.data.len() != channels {
        return Err(Error::Shape);
    }
    Ok(elementwise(input, |index, value| {
        if value < 0.0 {
            value * slopes.data[index / span]
        } else {
            value
        }
    }))
}

fn elementwise(input: &Tensor, change: impl Fn(usize, f32) -> f32) -> Tensor {
    let output = input
        .data
        .iter()
        .enumerate()
        .map(|(index, &value)| change(index, value))
        .collect();
    Tensor::new(input.shape.clone(), output)
}

fn combine(
    left: &Tensor,
    right: &Tensor,
    merge: impl Fn(f32, f32) -> f32,
) -> Result<Tensor, Error> {
    let scalar = right.data.len() == 1;
    if !scalar && left.shape != right.shape {
        return Err(Error::Shape);
    }
    Ok(elementwise(left, |index, value| {
        merge(value, right.data[if scalar { 0 } else { index }])
    }))
}

fn flatten(input: &Tensor) -> Result<Tensor, Error> {
    let &[batch, _, ..] = input.shape.as_slice() else {
        return Err(Error::Shape);
    };
    Ok(Tensor {
        shape: vec![batch, input.shape[1..].iter().product()],
        data: input.data.clone(),
    })
}

fn reshape(input: &Tensor, wanted: &Tensor) -> Result<Tensor, Error> {
    let &[first, _, last] = wanted.shape.as_slice() else {
        return Err(Error::Shape);
    };
    let fixed = first.checked_mul(last).ok_or(Error::Shape)?;
    if first < 1 || last < 1 || !input.data.len().is_multiple_of(fixed) {
        return Err(Error::Shape);
    }
    Ok(Tensor {
        shape: vec![first, input.data.len() / fixed, last],
        data: input.data.clone(),
    })
}

fn matrix_product(
    step: &Node,
    left: &Tensor,
    right: &Tensor,
    bias: Option<&Tensor>,
) -> Result<Tensor, Error> {
    let scaled = ["alpha", "beta"].iter().any(|name| {
        step.attributes
            .get(*name)
            .is_some_and(|value| value.number != 1.0)
    });
    if scaled {
        return Err(Error::ModelContent("scaled matrix product".to_owned()));
    }
    if integer(step, "transA") != 0 || integer(step, "transB") != 1 {
        return Err(Error::ModelContent("matrix layout".to_owned()));
    }
    let (&[1, width], &[columns, inner]) = (left.shape.as_slice(), right.shape.as_slice()) else {
        return Err(Error::Shape);
    };
    if width != inner {
        return Err(Error::Shape);
    }
    let mut output = vec![0.0f32; columns];
    parallel_chunks(&mut output, 1, |column, target| {
        let mut sum = 0.0f32;
        for (value, other) in right.data[column * inner..(column + 1) * inner]
            .iter()
            .zip(left.data.iter())
        {
            sum += value * other;
        }
        target[0] = sum;
    });
    if let Some(bias) = bias {
        if bias.data.len() != columns {
            return Err(Error::Shape);
        }
        for (sum, value) in output.iter_mut().zip(bias.data.iter()) {
            *sum += value;
        }
    }
    Ok(Tensor::new(vec![1, columns], output))
}

fn resize_nearest(step: &Node, input: &Tensor, scales: &Tensor) -> Result<Tensor, Error> {
    if text(step, "mode") != "nearest"
        || text(step, "coordinate_transformation_mode") != "asymmetric"
        || text(step, "nearest_mode") != "floor"
    {
        return Err(Error::ModelContent("resize mode".to_owned()));
    }
    let (&[_, channels, height, width], &[batch, depth, scale_y, scale_x]) =
        (input.shape.as_slice(), scales.data.as_slice())
    else {
        return Err(Error::Shape);
    };
    if batch != 1.0 || depth != 1.0 || scale_y < 1.0 || scale_x < 1.0 {
        return Err(Error::Shape);
    }
    let out_height = (height as f32 * scale_y) as usize;
    let out_width = (width as f32 * scale_x) as usize;
    let mut output = Vec::with_capacity(channels * out_height * out_width);
    for channel in 0..channels {
        for y in 0..out_height {
            let source_y = ((y as f32 / scale_y) as usize).min(height - 1);
            for x in 0..out_width {
                let source_x = ((x as f32 / scale_x) as usize).min(width - 1);
                output.push(input.data[(channel * height + source_y) * width + source_x]);
            }
        }
    }
    Ok(Tensor::new(
        vec![1, channels, out_height, out_width],
        output,
    ))
}

fn transpose(step: &Node, input: &Tensor) -> Result<Tensor, Error> {
    if list(step, "perm") != [0, 2, 3, 1] {
        return Err(Error::Shape);
    }
    let (channels, size) = single_batch(&input.shape)?;
    let span = size.height * size.width;
    let mut output = vec![0.0f32; channels * span];
    for channel in 0..channels {
        for position in 0..span {
            output[position * channels + channel] = input.data[channel * span + position];
        }
    }
    Ok(Tensor::new(
        vec![1, size.height, size.width, channels],
        output,
    ))
}
