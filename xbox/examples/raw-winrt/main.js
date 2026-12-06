// NativeScript on Xbox: system XAML (Windows.UI.Xaml) built from JavaScript (V8 jitless), plus
// @nativescript/canvas: 2D (Skia on Direct3D 12), WebGPU (wgpu on Direct3D 12) and WebGL (ANGLE on
// Direct3D 11), each in a SwapChainPanel. `//@step` lines split this file into scripts the host
// runs one after another (host.log names the step a native crash happened in).
const X = Windows.UI.Xaml;
const C = X.Controls;
const notes = [];
const attempt = (label, fn) => { try { return fn(); } catch (e) { notes.push(`${label}: ${e.message}`); } };

const color = (a, r, g, b) => Windows.UI.ColorHelper.FromArgb(a, r, g, b);
const brush = (a, r, g, b) => new X.Media.SolidColorBrush(color(a, r, g, b));
const thickness = (l, t, r, b) => ({ Left: l, Top: t, Right: r, Bottom: b });

function text(value, size, fg, bold) {
	const t = new C.TextBlock();
	t.Text = value;
	t.FontSize = size;
	t.Foreground = fg;
	t.TextWrapping = X.TextWrapping.Wrap;
	if (bold) attempt('weight', () => (t.FontWeight = Windows.UI.Text.FontWeights.SemiBold));
	return t;
}

// What we are running on, gathered through WinRT.
const info = Windows.System.Profile.AnalyticsInfo.VersionInfo;
const v = BigInt(info.DeviceFamilyVersion);
const osVersion = [48n, 32n, 16n, 0n].map((s) => (v >> s) & 0xffffn).join('.');
const t0 = Date.now();
let acc = 0;
for (let i = 0; i < 3e6; i++) acc = (acc + i * 31) % 1000003;
const benchMs = Date.now() - t0;

//@step layout
// Header (title, device line, a button and a live line), then a 2x2 grid of canvases.
const root = new C.Grid();
root.Background = brush(255, 11, 15, 25);
const page = new C.StackPanel();
page.HorizontalAlignment = X.HorizontalAlignment.Center;
page.VerticalAlignment = X.VerticalAlignment.Center;
root.Children.Append(page);

const header = new C.Grid();
attempt('headermargin', () => (header.Margin = thickness(0, 0, 0, 10)));
const titles = new C.StackPanel();
const title = text('NativeScript on Xbox', 30, brush(255, 101, 173, 241), true);
const device = text(`${info.DeviceFamily} ${osVersion}   V8 jitless   3M-iteration loop ${benchMs} ms   UI: Windows.UI.Xaml from JS`, 13, brush(255, 200, 210, 230), false);
titles.Children.Append(title);
titles.Children.Append(device);
header.Children.Append(titles);

const side = new C.StackPanel();
side.HorizontalAlignment = X.HorizontalAlignment.Right;
side.VerticalAlignment = X.VerticalAlignment.Center;
let presses = 0;
const button = new C.Button();
button.Content = 'Press A';
button.FontSize = 14;
button.HorizontalAlignment = X.HorizontalAlignment.Right;
attempt('click', () => {
	button.Click = new X.RoutedEventHandler(() => {
		presses++;
		button.Content = `Pressed ${presses}x (JS handler)`;
	});
});
side.Children.Append(button);
const live = text('', 12, brush(255, 140, 220, 160), false);
live.HorizontalAlignment = X.HorizontalAlignment.Right;
attempt('livemargin', () => (live.Margin = thickness(0, 4, 0, 0)));
side.Children.Append(live);
header.Children.Append(side);
page.Children.Append(header);

const grid = new C.Grid();
for (let i = 0; i < 2; i++) {
	grid.ColumnDefinitions.Append(new C.ColumnDefinition());
	grid.RowDefinitions.Append(new C.RowDefinition());
}
page.Children.Append(grid);

//@step windowcontent
X.Window.Current.Content = root;
attempt('focus', () => button.Focus(X.FocusState.Programmatic));

//@step timers
// No @nativescript/core here: use the runtime's timer primitive the way core's globals do.
const setIntervalNs = globalThis.setInterval ?? globalThis.__ns__setInterval;
let ticks = 0, promised = 'pending';
const tStart = Date.now();
Promise.resolve().then(() => (promised = 'resolved'));
setIntervalNs(() => {
	ticks++;
	live.Text = `setInterval ticks ${ticks}   uptime ${((Date.now() - tStart) / 1000).toFixed(0)} s   promise ${promised}`;
}, 250);

//@step canvas
// @nativescript/canvas. The addon (canvasnative.node) binds to the runtime's Node-API and installs
// globalThis.CanvasModule; ANGLE (libEGL/libGLESv2) sits next to it.
const loadAddon = globalThis.require ?? ((s) => __nsLoadNativeAddon(s, '', globalThis.__nsAppRoot || ''));
loadAddon('system_lib://canvasnative.node');
const W = 440, H = 190, SCALE = 2; // Xbox UWP: 960x540 effective px on a 1920x1080 output
function tile(index, caption) {
	const cell = new C.StackPanel();
	attempt('cellmargin', () => (cell.Margin = thickness(index % 2 ? 8 : 0, 0, index % 2 ? 0 : 8, 8)));
	C.Grid.SetColumn(cell, index % 2);
	C.Grid.SetRow(cell, index >> 1);
	const panel = new C.SwapChainPanel();
	panel.Width = W;
	panel.Height = H;
	cell.Children.Append(panel);
	const label = text(caption, 12, brush(255, 160, 175, 200), false);
	label.MaxWidth = W;
	attempt('capmargin', () => (label.Margin = thickness(2, 3, 0, 0)));
	cell.Children.Append(label);
	grid.Children.Append(cell);
	const host = new CanvasModule.NSCCanvas(NSWinRT.interop.pointerKey(panel));
	host.setSurfaceSize(W * SCALE, H * SCALE);
	host.setViewSize(W, H);
	host.setCompositionScale(SCALE, SCALE);
	return { host, label, panel, cell };
}
// Per-tile frame callbacks, run from one 16 ms interval; a throwing tile shows its error and stops.
const frames = [];
function addFrame(t, name, fn) {
	let n = 0, at = Date.now(), cost = 0;
	const entry = () => {
		const s = performance.now();
		fn();
		cost += performance.now() - s;
		const now = Date.now();
		if (++n && now - at >= 1000) {
			t.status?.(n, cost / n);
			n = 0; cost = 0; at = now;
		}
	};
	entry.fail = (e) => (t.label.Text = `${name} error: ${e?.message ?? e}`);
	frames.push(entry);
}

//@step canvas2d
const t2d = tile(0, '2D: Skia on Direct3D 12');
const ctx = CanvasModule.create2DContextWithPointer(BigInt(t2d.host.create2DContext(true, true, false, false, 0, true, false, false, false, false, -16777216, false, 0)));
ctx.scale(SCALE, SCALE);
const balls = Array.from({ length: 150 }, (_, i) => ({
	x: 20 + Math.random() * (W - 40), y: 20 + Math.random() * (H - 40),
	vx: (Math.random() < 0.5 ? -1 : 1) * (1 + Math.random() * 2), vy: (Math.random() < 0.5 ? -1 : 1) * (1 + Math.random() * 2),
	r: 4 + (i % 4) * 3, hue: (i * 47) % 360,
}));
t2d.status = (fps, ms) => (t2d.label.Text = `2D: Skia on Direct3D 12   ${balls.length} gradient balls   ${fps} fps   ${ms.toFixed(1)} ms/frame`);
addFrame(t2d, '2D', () => {
	const bg = ctx.createLinearGradient(0, 0, W, H);
	bg.addColorStop(0, '#16213a');
	bg.addColorStop(1, '#3a1640');
	ctx.fillStyle = bg;
	ctx.fillRect(0, 0, W, H);
	const spin = Date.now() / 20;
	for (const b of balls) {
		b.x += b.vx; b.y += b.vy;
		if (b.x < b.r || b.x > W - b.r) b.vx = -b.vx;
		if (b.y < b.r || b.y > H - b.r) b.vy = -b.vy;
		const g = ctx.createRadialGradient(b.x - b.r / 3, b.y - b.r / 3, 1, b.x, b.y, b.r);
		g.addColorStop(0, `hsl(${(b.hue + spin) % 360}, 90%, 75%)`);
		g.addColorStop(1, `hsl(${(b.hue + spin) % 360}, 80%, 45%)`);
		ctx.fillStyle = g;
		ctx.beginPath();
		ctx.arc(b.x, b.y, b.r, 0, Math.PI * 2);
		ctx.fill();
	}
	t2d.host.present();
});

//@step webgpu
const tgpu = tile(1, 'WebGPU: wgpu on Direct3D 12, starting...');
const SHADER = `
struct U { t: f32, aspect: f32, pad: vec2f };
@group(0) @binding(0) var<uniform> u: U;
struct VO { @builtin(position) p: vec4f, @location(0) uv: vec2f };
@vertex fn vs(@builtin(vertex_index) i: u32) -> VO {
	var pos = array<vec2f, 3>(vec2f(-1.0, -3.0), vec2f(-1.0, 1.0), vec2f(3.0, 1.0));
	var o: VO;
	o.p = vec4f(pos[i], 0.0, 1.0);
	o.uv = pos[i];
	return o;
}
@fragment fn fs(v: VO) -> @location(0) vec4f {
	let p = vec2f(v.uv.x * u.aspect, v.uv.y);
	let t = u.t;
	let c = sin(p.x * 3.0 + t) + sin(p.y * 4.0 - t * 1.3) + sin((p.x + p.y) * 2.5 + t * 0.7) + sin(length(p) * 6.0 - t * 2.0);
	var col = 0.5 + 0.5 * cos(vec3f(0.0, 2.1, 4.2) + c + t * 0.5);
	let a = t * 0.8;
	let q = mat2x2f(cos(a), -sin(a), sin(a), cos(a)) * p;
	let ring = smoothstep(0.035, 0.0, abs(length(q) - 0.6) - 0.02 * (2.0 + sin(atan2(q.y, q.x) * 6.0)));
	col = mix(col * 0.75, vec3f(1.0), ring);
	return vec4f(col, 1.0);
}`;
try {
	const gpu = new CanvasModule.GPU();
	tgpu.host.initWebGPUContext(BigInt(gpu.__getPointer()));
	const gctx = CanvasModule.createWebGPUContextWithPointer(BigInt(tgpu.host.nativeContext));
	const fail = (where, e) => (tgpu.label.Text = `WebGPU ${where}: ${e?.message ?? e}`);
	gpu.requestAdapter({}, (error, adapter) => {
		if (error || !adapter) return fail('adapter', error ?? 'none');
		adapter.requestDevice({}, (error, device) => {
			try {
				if (error || !device) return fail('device', error ?? 'none');
				let gpuError = false;
				device.setuncapturederror((type, message) => {
					gpuError = true;
					tgpu.label.Text = `WebGPU error ${type}: ${String(message).slice(0, 160)}`;
				});
				const format = gpu.getPreferredCanvasFormat();
				// RENDER_ATTACHMENT | COPY_SRC | COPY_DST, as packages/canvas's configure() always asks.
				gctx.configure({ device, format, usage: 0x13, alphaMode: 'opaque', colorSpace: 'srgb' });
				const module = device.createShaderModule({ code: SHADER });
				const pipeline = device.createRenderPipeline({
					layout: 'auto',
					vertex: { module, entryPoint: 'vs' },
					fragment: { module, entryPoint: 'fs', targets: [{ format }] },
					primitive: { topology: 'triangle-list' },
				});
				const uniforms = device.createBuffer({ size: 16, usage: 0x40 | 0x8 }); // UNIFORM | COPY_DST
				const bindGroup = device.createBindGroup({
					layout: pipeline.getBindGroupLayout(0),
					entries: [{ binding: 0, resource: { buffer: uniforms, offset: 0, size: 16 } }],
				});
				const queue = device.queue;
				const data = new Float32Array([0, W / H, 0, 0]);
				const bytes = new Uint8Array(data.buffer);
				const start = Date.now();
				tgpu.status = (fps) => !gpuError && (tgpu.label.Text = `WebGPU: wgpu on Direct3D 12, WGSL compiled with FXC   ${fps} fps`);
				addFrame(tgpu, 'WebGPU', () => {
					data[0] = (Date.now() - start) / 1000;
					queue.writeBuffer(uniforms, 0, bytes, 0, 16);
					const current = gctx.getCurrentTexture();
					const view = (current?.texture ?? current).createView();
					const encoder = device.createCommandEncoder();
					const pass = encoder.beginRenderPass({
						colorAttachments: [{ view, loadOp: 'clear', storeOp: 'store', clearValue: { r: 0, g: 0, b: 0, a: 1 } }],
					});
					pass.setPipeline(pipeline);
					pass.setBindGroup(0, bindGroup);
					pass.draw(3, 1, 0, 0);
					pass.end();
					queue.submit([encoder.finish()]);
					gctx.presentSurface();
				});
			} catch (e) {
				fail('setup', e);
			}
		});
	});
} catch (e) {
	tgpu.label.Text = `WebGPU init: ${e?.message ?? e}`;
}

//@step webgl
const tgl = tile(2, 'WebGL: ANGLE on Direct3D 11, starting...');
try {
	tgl.host.initContext('webgl', true, true, true, false, 0, true, false, false, false, false, true, 0);
	const gl = CanvasModule.createWebGLContext({ version: 1, alpha: true, antialias: true, depth: true }, BigInt(tgl.host.nativeContext));
	const GL = { VS: 0x8b31, FS: 0x8b30, ARRAY: 0x8892, STATIC: 0x88e4, FLOAT: 0x1406, TRIS: 4, COLOR: 0x4000, DEPTH: 0x100, DEPTH_TEST: 0x0b71, COMPILE: 0x8b81, LINK: 0x8b82 };
	const shader = (type, src) => {
		const s = gl.createShader(type);
		gl.shaderSource(s, src);
		gl.compileShader(s);
		if (!gl.getShaderParameter(s, GL.COMPILE)) throw new Error(gl.getShaderInfoLog(s));
		return s;
	};
	const program = gl.createProgram();
	gl.attachShader(program, shader(GL.VS, `
		attribute vec3 pos; attribute vec3 col; uniform mat4 mvp; varying vec3 vcol;
		void main() { vcol = col; gl_Position = mvp * vec4(pos, 1.0); }`));
	gl.attachShader(program, shader(GL.FS, `
		precision mediump float; varying vec3 vcol;
		void main() { gl_FragColor = vec4(vcol, 1.0); }`));
	gl.linkProgram(program);
	if (!gl.getProgramParameter(program, GL.LINK)) throw new Error(gl.getProgramInfoLog(program));
	gl.useProgram(program);
	// A cube, one color per face: 6 faces x 2 triangles x 3 vertices of (x, y, z, r, g, b).
	const faces = [
		[[1, 0, 0], [0.95, 0.3, 0.35]], [[-1, 0, 0], [0.3, 0.8, 0.45]], [[0, 1, 0], [0.35, 0.55, 0.95]],
		[[0, -1, 0], [0.95, 0.8, 0.3]], [[0, 0, 1], [0.75, 0.4, 0.95]], [[0, 0, -1], [0.3, 0.85, 0.9]],
	];
	const verts = [];
	for (const [n, c] of faces) {
		const a = n.findIndex((x) => x !== 0), b = (a + 1) % 3, d = (a + 2) % 3;
		const corner = (u, w) => { const p = [0, 0, 0]; p[a] = n[a]; p[b] = u; p[d] = w; return p; };
		for (const [u, w] of [[-1, -1], [1, -1], [1, 1], [-1, -1], [1, 1], [-1, 1]]) {
			const shade = 0.8 + 0.2 * ((u + w + 2) / 4);
			verts.push(...corner(u, w), c[0] * shade, c[1] * shade, c[2] * shade);
		}
	}
	const buffer = gl.createBuffer();
	gl.bindBuffer(GL.ARRAY, buffer);
	gl.bufferData(GL.ARRAY, new Float32Array(verts), GL.STATIC);
	const posLoc = gl.getAttribLocation(program, 'pos');
	const colLoc = gl.getAttribLocation(program, 'col');
	gl.enableVertexAttribArray(posLoc);
	gl.vertexAttribPointer(posLoc, 3, GL.FLOAT, false, 24, 0);
	gl.enableVertexAttribArray(colLoc);
	gl.vertexAttribPointer(colLoc, 3, GL.FLOAT, false, 24, 12);
	const mvpLoc = gl.getUniformLocation(program, 'mvp');
	gl.enable(GL.DEPTH_TEST);
	gl.viewport(0, 0, W * SCALE, H * SCALE);
	// Column-major 4x4 helpers.
	const mul = (a, b) => { const o = new Array(16).fill(0); for (let c = 0; c < 4; c++) for (let r = 0; r < 4; r++) for (let k = 0; k < 4; k++) o[c * 4 + r] += a[k * 4 + r] * b[c * 4 + k]; return o; };
	const persp = (f, asp, n, fa) => { const t = 1 / Math.tan(f / 2); return [t / asp, 0, 0, 0, 0, t, 0, 0, 0, 0, (fa + n) / (n - fa), -1, 0, 0, (2 * fa * n) / (n - fa), 0]; };
	const rotY = (a) => [Math.cos(a), 0, -Math.sin(a), 0, 0, 1, 0, 0, Math.sin(a), 0, Math.cos(a), 0, 0, 0, 0, 1];
	const rotX = (a) => [1, 0, 0, 0, 0, Math.cos(a), Math.sin(a), 0, 0, -Math.sin(a), Math.cos(a), 0, 0, 0, 0, 1];
	const move = (z) => [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, z, 1];
	const proj = persp(0.9, W / H, 0.1, 50);
	const start = Date.now();
	tgl.status = (fps, ms) => (tgl.label.Text = `WebGL: ANGLE on Direct3D 11   ${fps} fps   ${ms.toFixed(1)} ms/frame`);
	addFrame(tgl, 'WebGL', () => {
		const t = (Date.now() - start) / 1000;
		gl.clearColor(0.06, 0.08, 0.13, 1);
		gl.clear(GL.COLOR | GL.DEPTH);
		gl.uniformMatrix4fv(mvpLoc, false, new Float32Array(mul(proj, mul(move(-4.2), mul(rotX(t * 0.7), rotY(t))))));
		gl.drawArrays(GL.TRIS, 0, 36);
		tgl.host.present();
	});
} catch (e) {
	tgl.label.Text = `WebGL init: ${e?.message ?? e}`;
}

//@step addons
// Tile 3, one 2D canvas fed by the other canvas addons: Web Audio (audiocontext.node, WASAPI), an
// SVG badge (canvassvg.node) rendered into ImageData, and the gamepad (canvasgamepad.node).
const tmix = tile(3, 'Audio + SVG + Gamepad, starting...');
const parts = [];
try {
	const mctx = CanvasModule.create2DContextWithPointer(BigInt(tmix.host.create2DContext(true, true, false, false, 0, true, false, false, false, false, -16777216, false, 0)));

	// SVG: rendered once at device pixels straight into the ImageData's (zero-copy) bytes.
	let badge = null;
	attempt('svg', () => {
		loadAddon('system_lib://canvassvg.node');
		const S = 64 * SCALE;
		const doc = new SVGModule.SVGDocument(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
			<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#65adf1"/><stop offset="1" stop-color="#b061e8"/></linearGradient></defs>
			<rect x="2" y="2" width="60" height="60" rx="14" fill="url(#g)"/>
			<path d="M18 46V18l28 28V18" stroke="#fff" stroke-width="7" fill="none" stroke-linecap="round" stroke-linejoin="round"/>
			<circle cx="52" cy="12" r="5" fill="#9be15d"/></svg>`);
		badge = mctx.createImageData(S, S);
		doc.setContainerSize(64, 64); // logical units; a viewBox-only root is 100% of this
		doc.renderToBuffer(badge.data, S, S, SCALE, false);
		// putImageData copies, it doesn't blend: put the (premultiplied) badge over the tile color.
		const px = badge.data, bg = [0x0d, 0x14, 0x24];
		for (let i = 0; i < px.length; i += 4) {
			const k = 1 - px[i + 3] / 255;
			px[i] += bg[0] * k; px[i + 1] += bg[1] * k; px[i + 2] += bg[2] * k; px[i + 3] = 255;
		}
		parts.push('SVG');
	});

	// Web Audio: oscillator -> gain -> analyser -> speakers, stepping through an arpeggio.
	let analyser = null, wave = null, spectrum = null, note = '';
	attempt('audio', () => {
		const A = loadAddon('system_lib://audiocontext.node');
		const ac = new A.AudioContext();
		const osc = ac.createOscillator();
		osc.type = 'triangle';
		const gain = ac.createGain();
		gain.param('gain').value = 0.05; // quiet
		analyser = ac.createAnalyser();
		analyser.fftSize = 1024;
		osc.connect(gain);
		gain.connect(analyser);
		analyser.connect(ac.destination());
		osc.start();
		wave = new Uint8Array(analyser.fftSize);
		spectrum = new Uint8Array(analyser.frequencyBinCount);
		const names = ['C4', 'E4', 'G4', 'B4', 'C5', 'B4', 'G4', 'E4'];
		const freqs = [261.63, 329.63, 392.0, 493.88, 523.25, 493.88, 392.0, 329.63];
		let step = 0;
		const freq = osc.param('frequency');
		setIntervalNs(() => {
			const i = step++ % freqs.length;
			freq.setTargetAtTime(freqs[i], ac.currentTime, 0.01);
			note = `${names[i]} ${freqs[i].toFixed(0)} Hz`;
		}, 220);
		parts.push(`Audio ${ac.sampleRate} Hz`);
	});

	// Gamepad: the poller fills a Float32Array (layout: canvas-gamepad-napi/src/layout.rs).
	let pads = null, padBuf = null, padId = '';
	attempt('gamepad', () => {
		const G = loadAddon('system_lib://canvasgamepad.node');
		padBuf = new Float32Array(4 * 80);
		pads = new G.NSCGamepadPoller(() => (padId = ''));
		parts.push('Gamepad');
	});

	tmix.status = (fps, ms) => (tmix.label.Text = `${parts.join(' + ')}   ${fps} fps   ${ms.toFixed(1)} ms/frame${note ? '   ' + note : ''}`);
	addFrame(tmix, 'Audio/SVG/Gamepad', () => {
		mctx.setTransform(1, 0, 0, 1, 0, 0);
		mctx.fillStyle = '#0d1424';
		mctx.fillRect(0, 0, W * SCALE, H * SCALE);
		if (badge) mctx.putImageData(badge, 12 * SCALE, 12 * SCALE);
		mctx.setTransform(SCALE, 0, 0, SCALE, 0, 0);

		// Spectrum bars + waveform.
		if (analyser) {
			analyser.getByteFrequencyData(spectrum);
			const bars = 48, bw = (W - 100) / bars;
			for (let i = 0; i < bars; i++) {
				const v = spectrum[Math.floor((i * i) / 6)] / 255;
				mctx.fillStyle = `hsl(${200 + i * 3}, 80%, ${35 + v * 30}%)`;
				mctx.fillRect(90 + i * bw, H - 12 - v * 70, bw - 1.5, v * 70);
			}
			analyser.getByteTimeDomainData(wave);
			mctx.strokeStyle = '#9be15d';
			mctx.lineWidth = 1.5;
			mctx.beginPath();
			for (let i = 0; i < 256; i++) {
				const x = 90 + (i / 255) * (W - 100), y = 50 + Math.max(-1, Math.min(1, ((wave[i * 2] - 128) / 128) * 6)) * 36;
				i ? mctx.lineTo(x, y) : mctx.moveTo(x, y);
			}
			mctx.stroke();
		}

		// Gamepad 0: sticks, triggers, face buttons.
		if (pads) {
			pads.poll(padBuf);
			const connected = padBuf[0] > 0;
			if (connected && !padId) padId = pads.id(0);
			const cx = 12, cy = 100;
			mctx.font = '10px sans-serif';
			mctx.fillStyle = '#a0afc8';
			mctx.fillText(connected ? (padId || 'gamepad 0').slice(0, 22) : 'no gamepad', cx, cy - 6);
			for (const [k, ox] of [[5, 0], [7, 38]]) {
				mctx.strokeStyle = '#3a4a68';
				mctx.beginPath();
				mctx.arc(cx + 16 + ox, cy + 18, 14, 0, Math.PI * 2);
				mctx.stroke();
				mctx.fillStyle = '#65adf1';
				mctx.beginPath();
				mctx.arc(cx + 16 + ox + padBuf[k] * 12, cy + 18 + padBuf[k + 1] * 12, 4, 0, Math.PI * 2);
				mctx.fill();
			}
			const button = (i) => padBuf[13 + i * 2];
			[[0, '#5dbb4a'], [1, '#d9443c'], [2, '#3c7bd9'], [3, '#e3b52b']].forEach(([i, c], n) => {
				mctx.fillStyle = button(i) > 0 ? c : '#26324a';
				mctx.beginPath();
				mctx.arc(cx + 8 + n * 14, cy + 46, 5, 0, Math.PI * 2);
				mctx.fill();
			});
			mctx.fillStyle = '#26324a';
			mctx.fillRect(cx, cy + 56, 70, 4);
			mctx.fillRect(cx, cy + 64, 70, 4);
			mctx.fillStyle = '#b061e8';
			mctx.fillRect(cx, cy + 56, 70 * button(6), 4);
			mctx.fillRect(cx, cy + 64, 70 * button(7), 4);
		}
		tmix.host.present();
	});
} catch (e) {
	tmix.label.Text = `Audio/SVG/Gamepad init: ${e?.message ?? e}`;
}

//@step animate
setIntervalNs(() => {
	for (let i = frames.length - 1; i >= 0; i--) {
		try { frames[i](); } catch (e) { frames[i].fail(e); frames.splice(i, 1); }
	}
}, 16);

if (notes.length) throw new Error('UI built with notes: ' + notes.join(' | '));
