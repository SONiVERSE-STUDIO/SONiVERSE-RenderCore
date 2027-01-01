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
| 渲染 | 按方向进行双耳卷积，对符合条件的轨迹应用运动声源方位补偿。采用 512 点重叠保留 FFT，内部步长 128 帧（48 kHz 下约 2.67 毫秒）。这个步长**不是**设备端到端延迟。 |
| 低频 | LFE 使用独立的 120 Hz 低通路径，并做延迟对齐。 |
| 构建环境 | Rust 1.98 或更高版本、Cargo 及本机链接器。初版在 Windows x64 上完成构建和测试；其他平台请自行验证。 |

仓库提供独立渲染核心，不包含整套 SuperEncoder。解码、重采样、母版解析、设备输出、文件写入和编码由宿主应用负责。当前独立版使用内置 HRTF，不支持直接加载任意 SOFA 文件。

## 运动声源方位补偿

运动声源方位补偿针对的是**移动声源的方向滞后**。双耳卷积按块处理，不会逐采样重新计算方向滤波器。如果每次都用刚开始更新时的方向，声源在滤波器保持与过渡的这段时间里已经继续移动，渲染方向就可能落在轨迹后面。RenderCore 会在项目已经写好的运动轨迹里，选一个更适合这次滤波更新的方向。它不会修改原始轨迹，也不是在猜实时声源接下来会往哪走。

1. **求声源的直达方向。** 对符合条件的运动对象，按时间求值声源位置，计算从听者指向声源的单位方向向量。该方向用于选择左右耳滤波器，不用于模拟距离衰减或声波到达时间。
2. **在滤波更新窗口内取向。** 48 kHz 下，内部每 128 帧处理一步，约 2.67 毫秒。需要刷新方向滤波器时，先读取最多一步之后的已编排方向，估算这段轨迹的角速度，再把取向点往滤波器保持与过渡的中间靠。前瞻最多 8 步（约 21.33 毫秒），且不越过当前轨迹段末尾。提前读的只有位置元数据，不因此增加 PCM 缓冲。
3. **遇到不连续就回退。** 运动太小、变化太急、当前轨迹段快结束，或直线可能穿过听者、让方位突然翻转时，改用当前方向。硬跳转不应提前听到。固定声床和 LFE 不参与追踪。
4. **平滑更新双耳滤波。** 在选定方向附近插值实测响应，双耳延时与对齐后的滤波响应分开处理，再平滑切换滤波状态，卷积生成左右耳输出。追踪改变的是查 HRTF 的方向，不是换掉或重新生成 HRTF。

> **验证结果：**在一条预设圆弧轨迹上，启用运动声源方位补偿后，滤波控制方向相对参考轨迹的中点 RMS 误差从 **0.361° 降到 0.154°**，约下降 **57%**。这只是这一条测试轨迹上的控制指标，不代表人耳定位准确率、设备延迟或 Dolby 对比结果。实际运动听感请用耳机试听。

当前只追踪直达方位，不做房间几何射线、遮挡和反射模拟，不追踪听者头部，也不生成个人 HRTF。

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

> [下载 RenderCore 耳机试听](samples/orbit-d1-r3.wav) · 48 kHz / 16 位立体声 WAV。合成声源在约八秒内绕听者一圈。建议戴耳机、低音量试听，并关闭额外空间音效。定位听感会因听者和耳机佩戴而异。

```sh
cargo test --locked --release
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

命令行示例接收无文件头的 48 kHz 小端 Float32 单声道 PCM，输出无文件头的 48 kHz 交错立体声。最后两个参数依次为方位角和仰角，单位为度。请使用新的输出文件名。场景与分块处理也可参考[流式测试](tests/stream.rs)。

## 许可证与归属

本版本的 SONiVERSE STUDIO 自有代码采用 [MIT + No Claude（MITNC-1.0）](LICENSE)（`LicenseRef-MITNC-1.0`）。第 2 条排除了 Anthropic 及该条定义的相关方。此前以 MIT 发布的版本保留原许可。

约克大学测量数据和源自 libear 的坐标转换保留各自适用的 [Apache-2.0 许可](licenses/Apache-2.0.txt)；分发时请保留[第三方声明](NOTICE.md)。
