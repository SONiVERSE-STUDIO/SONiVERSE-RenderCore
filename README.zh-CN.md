<h1 align="center">SONiVERSE RenderCore</h1>

<p align="center"><strong>面向耳机监听与离线制作的 Rust 双耳渲染核心</strong></p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#耳机试听">耳机试听</a> ·
  <a href="#渲染链路">渲染链路</a> ·
  <a href="#d1">D1</a> ·
  <a href="#r3">R3</a> ·
  <a href="#测量结果">测量结果</a> ·
  <a href="#接入项目">接入项目</a>
</p>

一个短促的脉冲在左侧发出。下一帧，混音师把这个音频对象切到右侧。**脉冲尚未到达两耳的部分，该从哪边传来？**

RenderCore 的目标是让那一声在左边自然结束，下一声从右边到达。**D1** 计算声音从给定方位到达两耳时的时间差、声级差和频谱变化。**R3** 沿编排好的运动轨迹，为每一次发声选择方位。研发版进一步将这项选择细化到输入采样。

RenderCore 由 **SONiVERSE STUDIO 的 Jason** 使用 Rust 开发。它接收已解码的多声道 PCM 和场景元数据，输出供普通立体声耳机播放的左右声道。SONiVERSE SUPERENCODER 自 **4.6.5** 起将这套核心用于实时监听与离线双耳导出。这个独立仓库也可用于音频工具开发、对象轨迹研究和可重复的 DSP 测量。

| 从哪里开始 | 能用到什么 |
| --- | --- |
| [`main`][main-ref] | 默认使用 D1。开启 `d1_direct_rays` 后，R3 利用已编排的运动轨迹补偿滤波器更新的时间偏差。 |
| [`dsp/trajectory-continuity`][preview-ref] | 研发版。R3 为符合条件的连续点声源增加按发声时刻累加的处理。另有短时换位处理、精确声床标签和可选并行计算。 |

两个版本都默认关闭 R3。下文单独标明研发版能力。**直达声线**指从声源指向听者的直接路径，计算使用听者看向声源的方位。这里没有虚构墙面、反射、遮挡或混响。

## 耳机试听

戴上左右佩戴正确的耳机，从低音量开始。请先关闭设备的额外空间音效。三个文件使用同一段合成脉冲式噪声与扫频，每半秒响一次，约八秒绕行一周。

| 下载 WAV | 听什么 |
| --- | --- |
| [A · D1][audio-base] | 建立左右、正前和正后的听感基准。两版的这份文件逐字节相同。 |
| [B · D1 + R3 主分支][audio-main] | 与 A 对比，留意声源经过正前方时，短音的起音和尾部是否指向同一处。 |
| [C · D1 + R3 研发版][audio-preview] | 与 B 对比，留意左右交接和身后绕行的连续性。差异可能很小。 |

**约 0 秒正左 → 2 秒正前 → 4 秒正右 → 6 秒正后 → 8 秒回到左侧。**

对比 2 秒和 6 秒最有意思。在 C 中分别从这两个时刻起取 100 ms，按左右声道能量比计算，左声道相对右声道分别为 **−0.14 和 +0.08 dB**。左右声级都很接近，声源却分别位于正前和正后。这时可以听听两次起音的高频轮廓，记下自己感觉到的方位，再看轨迹。只看左右电平表很难回答这个问题。

[试听生成器](src/main.rs)使用固定种子 42。每个文件用一份增益同时调整左右耳，量化前两声道合计 RMS 为 0.04，保留原有耳间差。WAV 为 48 kHz、16 位、双声道，含尾音共 384,320 帧。该电平匹配只用于试听文件。耳形与耳机佩戴会影响前后和高度判断。

## 渲染链路

```text
48 kHz PCM + AdmScene
          │
  Route × gain(t) ─┬─ Object → direction / extent → D1 (+ R3) ─┐
                   ├─ Bed    → fixed bearing      → D1 ────────┤
                   └─ LFE    → 120 Hz low-pass    → L = R ─────┘
                                                               │
                   Float32 [L, R, L, R, …] ← aligned sum ──────┘
```

每条路由单独保留滤波历史。对象和声床在合成前已经各自完成双耳渲染，LFE 单独对齐后汇入。同一场景可以为回放和导出各建一个 `Renderer`，共用只读的 D1 数据，各自维护播放时间、滤波历史和待输出的采样。

### 场景如何变成位置

| 场景信息 | 具体处理 |
| --- | --- |
| 声源与时间 | `Route.channel` 从零计数，指向输入声道。`Position` 用秒描述起点和时长。首段建立位置，后续段从上一位置过渡到本段目标。对象启停与增益作用在滤波之前，已发出的尾音可以继续播放。 |
| 球坐标 | 正前为 0°，左为正，仰角向上为正。+170° 到 −170° 沿短弧穿过正后方。正距离值与方向分开传入，核心不会擅自增加距离衰减。 |
| 笛卡尔坐标 | 输入轴为右、前、上，听者方向轴为前、左、上。D1 对象使用 `atan2(−x, y)` 求水平角，并对房间坐标采用 BS.2127 点转换计算仰角。固定声床另有标签和原始方位规则。 |
| 声床与范围 | 每个声床声道保留自己的方位。研发版可区分 `M+090` 和 `M+110` 等明确角度。扩展声源在中心和角度边界采样，按功率估计幅度，减轻多方向相位抵消造成的高频损失。区域排除会限制可用方位。 |
| 尺寸和扩散 | 球坐标下的宽、高是完整角度。笛卡尔尺寸按横向投影近似计算，深度也会参与。声床和球坐标对象可按 `diffuse` 混入短全通滤波器产生的去相关信号。笛卡尔对象不启用此扩散支路。 |
| 运动与跳变 | `jump` 配合正的 `interpolation` 表示指定时长的过渡。没有过渡时间的换位按硬切处理。研发版进一步处理落在同一内部步长内的多次换位。 |

[场景类型与时间插值](src/adm.rs) · [坐标、滤波与混合](src/binaural_core.rs)

## D1

**同一个声音从侧面和后上方到来，头部遮挡、耳廓以及到达两耳的路程都会变化。** D1 用实测的左右耳脉冲响应（HRIR）描述这些变化。把响应变换到频域，就得到随方向变化的头相关传递函数（HRTF）。

| 听觉线索 | D1 如何处理 |
| --- | --- |
| 耳间时间差 ITD | 逐耳保留到达时刻。对齐和导出只移除共同偏移，左右耳的峰值仍可以出现在不同采样点。 |
| 耳间声级差 ILD | 测量库使用一个公共增益，保留头部遮挡造成的两耳强弱关系。按方向校准近耳与远耳响应。 |
| 耳间相位差 IPD | 把到达延时与剩余相位分开处理，插值后重建。中线附近逐渐收敛双耳差异，保留偏离中线后的方向变化。 |
| 前后与高度 | 用随方位和仰角变化的频谱峰谷提供线索。分别估计幅度和复数响应，减少把相邻方向的相位抵消误当作耳廓凹口的风险。 |

<details>
<summary><strong>从 794 个实测方向生成任意方位的双耳滤波器</strong></summary>

1. **准备数据。** 英国约克大学 SADIE II 的 Neumann KU 100 仿真人头测量数据经转换后存入 `SVHRTF02`。采样率为 48 kHz，每个方向为左右耳各保存 256 个抽头和独立延时。首次准备完成后，进程内各实例共享只读频谱与查找表。
2. **找时间基准。** 在每耳响应中找到首次达到该耳绝对峰值 15% 的位置，将它与 `Data.Delay` 一起用于相位基准。对足够密且间隔均匀的方位环平滑基准，保留剩余相位。最终延时由历史缓冲的整数位移和滤波器的分数相位共同实现，外部延时只计一次。
3. **在球面查找邻居。** 在上下两条仰角环上分别查找夹住目标方位的两个方向，跨越 ±180° 时环绕查找。最多四个节点共同提供延时、复数频谱和幅度。相消严重时限制幅度补偿，避免除以接近零的值。
4. **做方向校准。** 高频逐步混入左右镜像方向配对后的功率幅度。再按中线、侧向、前后与仰角调整双耳增益和相位。D1 的输出包含这层校准，因而可能和原始测量节点有差异。通用 KU 100 也无法代表每个人的耳廓。
5. **连续卷积。** 常规路径每次输出 128 帧。256 抽头需要至少 383 点线性卷积空间，使用 512 点重叠保留法。将左右两路实数装入一次复数 FFT 的实部和虚部，拆分后分别乘以两耳的滤波器，再合并做一次逆变换。更新滤波器时保留输入历史，旧响应与新响应在步长内交接。

从源码追踪一条声源（研发版快照）

[数据读取](src/sofa.rs) → [相位基准][timing] → [方向插值][neighbors] → [方向校准][direction] → [双耳 FFT][fft]

[原始数据与转换后文件的哈希](NOTICE.md)

</details>

### LFE 为什么单独处理

只有显式标记 `lfe: true` 的路由进入 LFE 支路。它经过一次 120 Hz、769 抽头的对称 Kaiser 窗低通，以相同电平送入两耳。普通对象的低音仍跟随自己的方位。宿主应检查输入路由，避免把同一条 LFE 重复送入。

现有 D1 标定将 −10 dB 路由项与 +17.3 dB 校准项相加，滤波前每耳名义增益为 **+7.3 dB**。最终电平还与频率和输入增益有关。[LFE 脉冲回归][lfe-test]检查两耳逐样本相同，50 Hz 约 +6.55 dB、120 Hz 约 +1.42 dB、1 kHz 低于 −82 dB。这组标定仅适用于当前实现。混音可能超过 ±1.0，交付前应检查峰值并预留余量。核心没有自动响度归一化或限幅器。

## R3

**关键在于方向跟随哪个时刻。** 同一声脉冲激发的滤波响应，开头和末尾可能落在不同的处理块里。如果只按输出时刻切换滤波器，后半段响应就可能被带到声源的新位置。RenderCore 从控制时序、采样时序和事件边界三个角度解决这个问题。

### 轨迹补偿 · 两个版本

方向变化较小时，D1 可以复用滤波器。重新计算时还要让新旧滤波器平滑交接。对连续移动的对象，保持和交接都可能让听到的位置滞后。

[R3 方位补偿][anchor]从已编排的方向曲线估计短时角速度，把采样方位向下一次保持区间的中心移动，并计入半个滤波器过渡步长。最多读取后续 8 个步长的**位置数据**，且不越过当前运动段。遇到硬切、近乎不动或突然大转向时会限制或放弃补偿。这个过程不提前读取音频。研发版在适用的常规路径上保留了这套算法。

### 让每次发声带着自己的方向结束 · 研发版

考虑某一帧 `n` 发出的声音。R3 在包围它的两个时间点计算 D1 响应，再用这帧输入对应的**同一个权重**计算它在两耳的完整贡献。两耳仍各用自己的延时与脉冲响应。以后声源转弯时，已写入的贡献会按原计划播放。

<details>
<summary><strong>采样级累加公式、轨迹细分与适用条件</strong></summary>

在区间 `[a, b)` 中，`x[n]` 是已应用场景增益的输入，`e` 是耳朵，`k` 为抽头编号。端点响应 `h0`、`h1` 已包含分数延时，`d0`、`d1` 是各自的整数采样偏移。对每一耳和每一抽头执行下式。

```text
w = (n - a) / (b - a)
y[e, n + d0[e] + k] += (1 - w) * x[n] * h0[e, k]
y[e, n + d1[e] + k] +=      w  * x[n] * h1[e, k]
```

**如何选择两个时间点？**

- 先在控制点、过渡结束和对象启停位置划分区间。边界位于两帧之间时，保留跨界的单帧区间，避免提前执行下一条指令。
- 对快速转弯按单位方向向量的弦长做二分细化。这样即使声源非常接近听者，短距离的位移造成大幅转向也能得到额外采样。
- 小角度同样可能跨过变化剧烈的耳廓响应。对角度规则尚未拆分且至少长 4 帧的区间，若整数偏移一致，计算两耳全部抽头的相对变化 `E = √(2Σ(h1−h0)² / Σ(h0²+h1²))`。按 `ceil(E / 0.24)` 取 1 至 4 段。整数偏移变化时拆为两段。0.24 是划分计算量的经验阈值，不能据此推断感知误差上限。
- 每条适用路由预分配三套端点响应和每耳 2,048 个采样的累加空间。每步取走已经到时的输出，剩余贡献留给后续步长。这块空间保存滤波尾音，无须等待 2,048 帧的新输入。

**适用范围。** 连续、方向变化明确的定向点声源，采用正距离球坐标或连贯的笛卡尔坐标。静止、仅距离改变、声床、LFE、带尺寸或扩散的声源、区域限制、硬切、时间断层、极密控制点及可能穿过听者原点的路径仍走相应的常规处理。开启 R3 不代表所有声源都要经过时域累加。

[端点选择与累加实现][source-time] · [运动轨迹与边界用例][continuity]

</details>

### 只去右侧半毫秒 · 研发版

48 kHz 下，一个内部步长是 128 帧。让一个声源从左侧跳到右侧，停留 **24 帧（0.5 ms）** 后回到左侧。只观察这一步的起点和终点，会误以为它从未移动。

| 发声帧 | 159 | 160 | 168 | 183 | 184 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 应采用的方向 | 左 | 右 | 右 | 右 | 左 |

研发版在输入端按事件边界[分配独立滤波历史][histories]，让上一段的尾音和下一段的新声短暂共存，排空后复用历史槽位。此修正对 R3 开关两种状态都生效。[回归测试][event-test]分别用 1、127、128、511、1,024 帧送入这段轨迹。上述五个位置的脉冲与对应静止声源的最大样本差都小于 `10⁻⁶`。

**哪些是 RenderCore 的设计？** 实测 HRTF、卷积、时变滤波和插值都是已有方法。RenderCore 将方位控制、两耳响应变化、每次发声的完整贡献以及硬切前后的滤波历史分开管理。这样可以单独核查声源经过哪里、信号如何变化、旧尾音有没有被移动。

## 测量结果

### 在正确方向上发声了吗

对同一个发声时刻做两次渲染。一次让声源沿轨迹运动并发出一个脉冲，另一次把 D1 固定在该帧的编排方位，发出同样的脉冲。对齐共同延时后，比较整段双耳响应。越接近静止参考，相对残差越负，耳间相位误差越接近零。

下表两项误差中的箭头均表示 **[主分支 R3 快照][main-snap] → [研发版 R3 快照][preview-snap]**。两端都开启 R3，运行同一份[轨迹探针][probe]。环绕试听与这里的脉冲测量使用不同的信号。

| 合成探针 | 脉冲数 | 相对残差 dB | 加权耳间相位 RMS 误差 rad |
| --- | ---: | ---: | ---: |
| `normal` | 91 | −13.53 → −45.48 | 0.22558 → 0.00230 |
| `edges` | 26 | −13.15 → −61.72 | 0.20024 → 0.00065 |
| `holdout` | 36 | −12.24 → −44.53 | 0.10211 → 0.00224 |
| `blind` | 15 | −15.66 → −43.14 | 0.02756 → 0.00105 |

91 个常规位置覆盖前方、镜像、后方、侧面、高度、跨 ±180° 和笛卡尔运动。研发版该组最差单点残差为 **−34.63 dB**。两版另有 9 个静止对照，组内残差都达到探针的 −300 dB 显示下限。

<details>
<summary><strong>怎样读这些数字</strong></summary>

- 相对残差为 `10 log₁₀(Σ|运动输出 − 定点参考|² / Σ|定点参考|²)`。两耳和组内所有探针一起统计。
- 在同一个 960 帧窗口内测量 200–1,500 Hz 和 6–12 kHz 两个频段的耳间相位差，按参考信号较弱一耳在该频点的功率加权。左右耳没有分别移峰。
- 同一批 91 个位置，低频相位拟合的耳间时差绝对误差中位数从 0.366 降至 0.000133 个采样，双耳声级差绝对误差中位数从 0.170 降至 0.00294 dB。这些数值衡量与**本库静态 D1** 的一致性。
- `edges` 侧重折返和快速运动。`holdout` 和 `blind` 都是现已公开的额外合成轨迹。没有参与者听辨数据。要评估新算法的泛化能力，应另留未参与调优的轨迹。

</details>

### 多对象的实时预算 · 研发版

48 kHz 下，宿主每次提交 512 帧，下一块到来前有 **10.67 ms**。下面是 Windows x64、Xeon E5-2686 v4、Rust 1.99.1 Release 的一次实测。每项预热 32 块，再连续计时 512 次 `process_into` 调用。单位均为毫秒。

| 运动路由 | 处理 | 并行数 | P50 | P95 | P99 | 最慢 | 超时 |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 16 | D1 | 1 | 3.00 | 3.11 | 3.17 | 3.40 | 0/512 |
| 16 | D1 + R3 | 1 | 3.47 | 3.90 | 4.13 | 5.60 | 0/512 |
| 118 | D1 | 8 | 3.14 | 3.39 | 4.26 | 5.07 | 0/512 |
| 118 | D1 + R3 | 8 | 4.13 | 4.61 | 5.13 | 6.09 | 0/512 |

`Renderer::new` 为串行。研发版 `Renderer::new_parallel` 在至少有 64 条非 LFE 路由且硬件允许时，可让调用线程和工作线程共同计算，最多 8 路并行。各声源独立计算，按原路由顺序求和，保留浮点加法的顺序。`processing_lanes()` 返回实际并行数。

四组结果逐一与串行参考比对，每组含尾音的 **558,336 个 Float32 值**均逐位相同。并行调用会等待当前步长的工作线程完成，应放在生产线程，设备回调只取就绪 PCM。表中没有计入解码、设备、调度队列或文件写出。实际负载还取决于转弯密度和目标硬件。

[并行实现][parallel] · [实时与离线并发回归][parallel-test] · [测量程序][bench]

## 接入项目

### 先在本机听到输出

使用 Rust 1.98 或更高版本、Cargo 和本机链接器。以下流程在 Windows x64 上验证。生成目录和输出文件需使用尚不存在的名称。

```sh
git clone https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore.git
cd SONiVERSE-RenderCore
cargo test --locked --release
cargo run --locked --release -- demo orbit
```

打开 `orbit/orbit-d1.wav` 和 `orbit/orbit-d1-r3.wav` 即可对照主分支 A、B。要测试自己的单声道信号，准备无文件头、48 kHz、小端、有限值 Float32 PCM。下面把它放在左侧 60°、上方 20°，用静态 D1 输出同格式的交错立体声，已去除共同延时并保留尾音。

```sh
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

<details>
<summary><strong>复现研发版试听和两版测量</strong></summary>

从另一个工作目录开始。这里的 `demo` 生成 A 和 C。示例程序仅在研发分支提供。

```sh
git clone --branch dsp/trajectory-continuity https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore.git RenderCore-r3
cd RenderCore-r3
cargo test --locked --release
cargo run --locked --release -- demo orbit
cargo run --locked --release --example source_time_probe
cargo run --locked --release --example source_time_probe -- --holdout
cargo run --locked --release --example source_time_probe -- --blind
cargo run --locked --release --example motion_bench -- --parallel --verify
```

测量使用 [`ffc7929`][main-snap] 和 [`8549427`][preview-snap]。如需精确复现，请使用这两个提交。在主分支快照的临时副本中，将研发版的 [`source_time_probe.rs`][probe] 原样放入 `examples/`，运行上面三条同名探针命令即可比较。性能表仅测研发版。`--verify` 会用相同输入分别运行串行和所选配置，核对输出与尾音。

</details>

### 从 Rust 驱动一个移动对象

包名为 `soniverse-binaural`，当前通过路径依赖接入。项目目录与本仓库并排时，可在宿主的 `Cargo.toml` 添加以下依赖。使用研发版时将路径改为 `../RenderCore-r3`。交付前固定已验证的提交。

```toml
[dependencies]
soniverse-binaural = { path = "../SONiVERSE-RenderCore" }
```

下面一秒钟的场景从左前方移动到右前方，途中发出四次脉冲。`gain` 需明确赋值，默认值为零。球坐标左正，`polar()` 辅助函数右正，所以同一方位在两处符号相反。

```rust
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pose = |time, duration, az: f64| Position {
        time, duration, gain: 1.0,
        xyz: polar(-az, 10.0),
        spherical: Some([az, 10.0, 1.0]),
        ..Default::default()
    };
    let scene = AdmScene {
        sample_rate: 48_000, channels: 1, frames: 48_000,
        routes: vec![Route {
            channel: 0,
            positions: vec![pose(0.0, 0.01, 60.0), pose(0.01, 0.99, -60.0)],
            ..Default::default()
        }],
    };

    let mut r = Renderer::new(&scene, &Settings { d1_direct_rays: true })?;
    let mut mono = vec![0.0_f32; scene.frames as usize];
    for i in [6_000, 18_000, 30_000, 42_000] {
        mono[i] = 0.1;
    }
    let mut block = [0.0; 2 * 512];
    let mut stereo = Vec::new();
    for (i, input) in mono.chunks(512).enumerate() {
        let written = r.process_into(input, (i * 512) as f64 / 48_000.0, &mut block)?;
        stereo.extend_from_slice(&block[..written]);
    }
    stereo.extend(r.tail()?);
    stereo.drain(..2 * r.delay());
    assert!(stereo.iter().any(|s| s.abs() > 0.0));
    Ok(())
}
```

### 流式使用时的四个约定

1. **输入。** 使用有限值、交错排列的 48 kHz Float32 PCM，每块包含整数帧。每帧输入需要两个输出采样的空间。`process_into` 的返回值按 Float32 **采样数**计，`delay()` 则按**帧**计。
2. **时钟。** 第一个非空块给出时间原点，之后按累计输入帧推进。改变分块大小不会重置滤波器。跳转或重播时用新实例，需要前文的响应时从目标点之前预渲染。
3. **对齐。** 无 LFE 时的共同偏移为 192 帧（4 ms），其中 128 帧为步长缓冲、64 帧为基准延时。有对齐的 LFE 时为 512 帧（10.67 ms）。实时宿主按此安排时间轴，文件导出在整段开头去掉一次共同偏移，避免每块或每耳分别裁切。
4. **收尾。** 最后一块可以不足 128 帧。输入结束后调用一次 `tail()` 并追加返回值。[排空过程][drain]用静音阈值判断结束，最多补 4,096 帧，最后 64 帧淡出。重复调用不会再次返回同一段尾音。

[公共接口](src/lib.rs) · [分块与镜像测试](tests/stream.rs) · [完整命令行实现](src/main.rs)

## 项目边界与许可

本库专注于已解码场景的双耳渲染。母版文件解析、编解码、重采样、音频设备和交付封装由宿主负责。独立版使用内置 D1 数据库，不提供个人 SOFA 导入、头部追踪或房间声学模拟。RenderCore 由 SONiVERSE 独立实现，未使用 Dolby 双耳算法、SDK 或 HRTF，未获得 Dolby 认证或背书。

- SONiVERSE STUDIO 自有部分采用 [MIT + No Claude（MITNC-1.0）](LICENSE)，标识为 `LicenseRef-MITNC-1.0`。第 2 条排除 Anthropic 及条款定义的相关方。此前以 MIT 发布的版本保留原条款。
- 约克大学 SADIE II 数据和源自 EBU libear 的 BS.2127 坐标转换数学保留适用的 [Apache-2.0 许可](licenses/Apache-2.0.txt)。分发这些材料和试听样本时请保留[第三方归属及声明](NOTICE.md)。[Cargo.toml](Cargo.toml) 中唯一的直接 Rust 依赖为 `anyhow`。

[main-ref]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/main
[preview-ref]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/dsp/trajectory-continuity
[main-snap]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/ffc79292a8099675904a958570cecfa746a955bbd8a3607af43803d753ec005c
[preview-snap]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9
[audio-main]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/ffc79292a8099675904a958570cecfa746a955bbd8a3607af43803d753ec005c/samples/orbit-d1-r3.wav?raw=true
[audio-preview]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/samples/orbit-d1-r3.wav?raw=true
[source-time]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/source_time.rs
[continuity]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/continuity.rs
[probe]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/examples/source_time_probe.rs
[parallel]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/parallel.rs
[parallel-test]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/parallel.rs
[bench]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/examples/motion_bench.rs
[audio-base]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/ffc79292a8099675904a958570cecfa746a955bbd8a3607af43803d753ec005c/samples/orbit-d1.wav?raw=true
[anchor]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1328
[histories]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1218
[neighbors]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L277
[timing]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L523
[direction]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L755
[fft]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1956
[drain]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1741
[lfe-test]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/continuity.rs#L219
[event-test]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/continuity.rs#L78
