<h1 align="center">SONiVERSE RenderCore</h1>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#功能与技术参数">技术参数</a> ·
  <a href="#运动声源方位补偿">方位补偿</a> ·
  <a href="#接入自己的项目">接入指南</a> ·
  <a href="#本地测试与试听">测试与试听</a>
</p>

**RenderCore** 是 **SONiVERSE STUDIO 团队成员 Jason 开发的全新 Rust 双耳渲染系统**。它把解码后的音频和声源位置渲染为耳机用的双声道音频，支持固定声源和运动声源。核心已集成到 **SONiVERSE SUPERENCODER 4.6.5**，用于实时双耳回放与离线双耳渲染导出。

> **RenderCore 是独立实现，与 Dolby（杜比）的双耳渲染技术无关。不使用也不依赖 Dolby 的双耳渲染技术、SDK 或 HRTF 数据，未与 Dolby 合作，也未获得其认证或背书。**

## 功能与技术参数

| 项目 | 规格 |
| --- | --- |
| 音频接口 | 输入为 48 kHz、交错排列的有限值 Float32 PCM；输出为同采样率的 Float32 交错立体声，顺序为左、右。 |
| 空间场景 | 支持从零开始的声道路由、固定或运动声源、线性增益、声床路由与 LFE。位置可用笛卡尔坐标或球坐标表示。 |
| 坐标约定 | 笛卡尔坐标依次为右、前、上；球坐标的方位角以左为正，仰角以上为正。调用辅助函数 `polar()` 时需将方位角取反，因为该函数以右为正。 |
| 实测 HRTF | 内置约克大学 SADIE II 的 Neumann KU 100 仿真人头实测数据：794 个方向，每方向每耳 256 个 HRIR 抽头，保留各耳延时，整库采用同一个增益。[数据来源与许可](NOTICE.md)。 |
| 渲染 | D1 采用 512 点频域处理，内部步长 128 帧，48 kHz 下约 2.67 毫秒。连续点声源按发声时刻在时域累加，其他双耳声源保留原卷积路径。设备延迟另计。 |
| 低频 | LFE 使用独立的 120 Hz 低通路径，并做延迟对齐。 |
| 构建环境 | Rust 1.98 或更高版本、Cargo 及本机链接器。初版在 Windows x64 上完成构建和测试；其他平台请自行验证。 |

仓库提供独立渲染核心，不包含整套 SuperEncoder。解码、重采样、母版解析、设备输出、文件写入和编码由宿主应用负责。当前独立版使用内置 HRTF，不支持直接加载任意 SOFA 文件。

## 运动声源方位补偿

对已编排的运动声源，可用 `Settings { d1_direct_rays: true }` 开启直达声轨迹。独立库默认关闭。移动对象发出一声短音时，**发声那一刻的方位**决定两耳听到的整段响应。即便对象紧接着转弯，已经发出的声音也会沿原方向结束。

1. 按输入采样时间读取球坐标短弧或笛卡尔坐标的方位。遇到事件时切开区间，时间落在两个采样之间时同时保留前后两个边界。
2. 计算区间两端的 D1 响应。转弯时按方向变化细分，常规区间再按左右耳合计的响应变化细分。两耳使用相同的插值权重，各自保留原有延时与频谱。
3. 将每个输入采样的完整响应累加到预先分配的缓冲区，不读取未来音频。结束时排空一次。仅用 D1 时公共处理偏移仍为 192 帧，含对齐的 LFE 时为 512 帧。

发声时刻定位适用于连续运动的定向点声源。静止和纯距离变化、声床、LFE、扩散、排除区域、硬切、时间中断、过于密集的控制点和穿越原点等情形保留既有路径。模型只处理直达声，未模拟墙面、头部追踪或个体化耳形。

**信号对照。** 把每个发声方位的静态 D1 输出作为参考。相比[上一版 R3](https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/5c06f34069c9a6f83d32e5c48dbc4258b0fe5fa23cda804e78b99da59c216f83)，91 个位置的立体声相对残差从 −13.53 降至 −45.48 dB，加权耳间相位均方根误差从 0.226 降至 0.0023 弧度。36 个独立留样的残差从 −12.24 降至 −44.53 dB，另 15 个盲测位置从 −15.66 降至 −43.14 dB。这些合成输入现已公开，便于复现。下一轮应另选留样。数据表示与本库静态响应的一致程度，前后和高度听感仍需要戴耳机判断。

**计算成本。** 测试电脑上，48 kHz 下 118 路连续运动每 512 帧预算 10.67 毫秒，P99 从约 3.48 增至 5.71 毫秒，正式计时 512 次无超时。多路同时急转等情况需要在目标硬件上另测。

### 短时换位和密集场景

对象瞬间换位时，输入在指定帧切到新方向，旧方向的滤波尾音独立结束。即使对象只在另一侧停留不到 128 帧，也会按实际时间渲染。显式设置了过渡时间的运动继续插值。带数字方位的声床标签保留写定方向。

`Renderer::new` 使用单线程。密集场景可调用 `Renderer::new_parallel(&scene, &settings)?`，通过 `renderer.processing_lanes()` 核对实际并行数。至少有 64 路非 LFE 声源且设备允许时，最多使用 8 条并行通道。每次只处理当前步长，各声源独立计算，生产线程按原顺序混合。设备回调只需消费就绪的 PCM。并行处理不增加音频前瞻。

运行 `cargo run --locked --release --example motion_bench -- --parallel --verify` 可逐样本比较串行与并行输出和尾音，并测量本机处理 512 帧所需时间。设备延迟和主观定位需另行验证。

## 接入自己的项目

1. **添加依赖。** 克隆本仓库，在自己的 `Cargo.toml` 里添加本地路径依赖，正式使用时固定到测试过的提交。Cargo 包名是 `soniverse-binaural`，Rust 导入名是 `soniverse_binaural`，目前未发布到 crates.io。
2. **准备音频和场景。** 把音频解码并按需重采样成 48 kHz 交错 Float32 PCM。创建 `AdmScene`，指定输入声道数及从零开始的 `Route` 路由。移动声源按时间顺序提供 `Position`，时间和时长用秒，增益用线性值。
3. **按时间连续渲染。** 每条连续音频流创建一个 `Renderer`，不要在音频回调里初始化。每次向 `process_into()` 传入相邻的音频块和它的起始时间，每帧预留两个输出样本。返回值是**样本数**，而 `delay()` 返回**帧数**。
4. **区分回放和导出。** 实时回放把返回的立体声送给设备，分别管理渲染和设备缓冲，不要逐块剪掉延迟。离线导出只在结尾调用一次 `tail()`；需要与原始时间线对齐时，只补偿一次共同延迟，编码前检查峰值。跳转或时间线中断后重建渲染器。

```toml
[dependencies]
soniverse-binaural = { path = "../SONiVERSE-RenderCore" }
```

以下示例把一个固定声源渲染成内存中的立体声：

```rust
use soniverse_binaural::{adm::{polar, AdmScene, Position, Route}, Renderer, Settings};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = Position {
        time: 0.0,
        duration: 1.0,
        gain: 1.0,
        xyz: polar(-30.0, 10.0),
        spherical: Some([30.0, 10.0, 1.0]),
        ..Default::default()
    };
    let scene = AdmScene {
        sample_rate: 48_000,
        channels: 1,
        frames: 48_000,
        routes: vec![Route { channel: 0, positions: vec![source], ..Default::default() }],
    };

    let mut renderer = Renderer::new(&scene, &Settings::default())?;
    let mut input = vec![0.0_f32; 48_000];
    input[0] = 0.1;
    let mut stereo = Vec::new();
    let mut output = [0.0_f32; 1024];

    for (i, block) in input.chunks(512).enumerate() {
        let seconds = (i * 512) as f64 / 48_000.0;
        let samples_written = renderer.process_into(block, seconds, &mut output)?;
        stereo.extend_from_slice(&output[..samples_written]);
    }

    // Offline only: append the tail and compensate the common delay once.
    let delay_frames = renderer.delay();
    stereo.extend(renderer.tail()?);
    stereo.drain(..2 * delay_frames);
    assert!(stereo.iter().any(|sample| sample.abs() > 0.0));
    Ok(())
}
```

如果宿主不是 Rust，可以将核心封装为原生库，加一层小型 C ABI 接口，或单独运行渲染进程。本仓库目前不附带这些桥接层。

## 本地测试与试听

> 低音量戴立体声耳机，对比 [D1](samples/orbit-d1.wav) 和 [D1 加 R3](samples/orbit-d1-r3.wav)。两段均为同一份八秒合成扫频和噪声，从左侧开始，经前方、右侧和后方绕回左侧。每段只用一个左右联动的增益匹配均方根电平。关闭其他空间音效，交换顺序再听一轮，留意正中和后方的移动是否连贯。生成试听时请使用新目录。

```sh
cargo test --locked --release
cargo run --locked --release --example source_time_probe
cargo run --locked --release --example source_time_probe -- --holdout
cargo run --locked --release --example source_time_probe -- --blind
cargo run --locked --release -- demo new-listening-dir
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

命令行示例接收无文件头的 48 kHz 小端 Float32 单声道 PCM，输出无文件头的 48 kHz 交错立体声。最后两个参数依次为方位角和仰角，单位为度。请使用新的输出文件名。场景与分块处理也可参考[流式测试](tests/stream.rs)。

## 许可证与归属

本版本的 SONiVERSE STUDIO 自有代码采用 [MIT + No Claude（MITNC-1.0）](LICENSE)（`LicenseRef-MITNC-1.0`）。第 2 条排除了 Anthropic 及该条定义的相关方。此前以 MIT 发布的版本保留原许可。

约克大学测量数据和源自 libear 的坐标转换保留各自适用的 [Apache-2.0 许可](licenses/Apache-2.0.txt)；分发时请保留[第三方声明](NOTICE.md)。
