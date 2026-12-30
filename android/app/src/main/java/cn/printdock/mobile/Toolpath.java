package cn.printdock.mobile;

import static android.opengl.GLES20.*;

import android.content.Context;
import android.opengl.*;
import android.view.*;

import org.json.*;

import java.io.*;
import java.nio.*;
import java.nio.channels.*;
import java.nio.charset.StandardCharsets;

import javax.microedition.khronos.egl.EGLConfig;
import javax.microedition.khronos.opengles.GL10;

final class Toolpath {
    final JSONObject meta;
    final FloatBuffer points;
    final ByteBuffer shade;
    final int[] offsets;
    final double[] heights;
    final float[] center = new float[3];
    final float diameter;

    int layers() {
        return heights.length;
    }

    private static void require(boolean condition) throws IOException {
        if (!condition) throw new Files.Problem("刀路数据不完整或格式异常");
    }

    Toolpath(InputStream in) throws Exception {
        DataInputStream data = new DataInputStream(in);
        int length = Integer.reverseBytes(data.readInt());
        require(length > 0 && length <= (8 << 20));
        byte[] header = new byte[length];
        data.readFully(header);
        meta = new JSONObject(new String(header, StandardCharsets.UTF_8));
        require("delta-um".equals(meta.getString("encoding")));
        JSONArray layers = meta.getJSONArray("layers");
        require(layers.length() > 0 && layers.length() <= 50000);
        offsets = new int[layers.length() + 1];
        heights = new double[layers.length()];
        for (int i = 0; i < layers.length(); i++) {
            JSONObject layer = layers.getJSONObject(i);
            long count = layer.getLong("count");
            require(
                    layer.getLong("start") == offsets[i] / 2
                            && count >= 0
                            && count <= (5000000 - offsets[i]) / 2);
            heights[i] = layer.getDouble("z");
            offsets[i + 1] = offsets[i] + 2 * (int) count;
        }
        require(offsets[layers.length()] > 0);
        int size = offsets[layers.length()] * 12;
        ByteBuffer bytes = ByteBuffer.allocateDirect(size).order(ByteOrder.LITTLE_ENDIAN);
        ReadableByteChannel channel = Channels.newChannel(in);
        while (bytes.hasRemaining()) require(channel.read(bytes) >= 0);
        require(in.read() == -1);
        bytes.flip();
        long[] coord = new long[3];
        float[] min = {Float.MAX_VALUE, Float.MAX_VALUE, Float.MAX_VALUE},
                max = {-Float.MAX_VALUE, -Float.MAX_VALUE, -Float.MAX_VALUE};
        IntBuffer deltas = bytes.asIntBuffer();
        points = bytes.asFloatBuffer();
        for (int i = 0; i < points.limit(); i++) {
            int d = i % 3;
            coord[d] += deltas.get(i);
            float value = coord[d] / 1000f;
            require(Math.abs(value) < 100000);
            points.put(i, value);
            min[d] = Math.min(min[d], value);
            max[d] = Math.max(max[d], value);
        }
        float square = 0;
        for (int i = 0; i < 3; i++) {
            center[i] = (min[i] + max[i]) / 2;
            float span = max[i] - min[i];
            square += span * span;
        }
        diameter = (float) Math.sqrt(square);
        require(diameter > 0);
        // Each line pair has one surface direction. Store one byte per vertex.
        shade = ByteBuffer.allocateDirect(points.limit() / 3);
        for (int i = 0; i < points.limit(); i += 6) {
            float dx = points.get(i + 3) - points.get(i),
                    dy = points.get(i + 4) - points.get(i + 1);
            float u = dx * .91f + dy * .41f;
            byte light = (byte) (255 * u * u / Math.max(1e-8f, dx * dx + dy * dy));
            shade.put(light).put(light);
        }
        shade.flip();
    }
}

// Created only after a validated toolpath is available, never inflated from XML.
@android.annotation.SuppressLint("ViewConstructor")
final class TraceView extends GLSurfaceView implements GLSurfaceView.Renderer {
    private final Toolpath trace;
    private final ScaleGestureDetector scale;
    private final float[] projection = new float[16], view = new float[16], matrix = new float[16];
    private int program, position, light, color, transform, base, gridCount;
    private float aspect = 1, px, py;
    private volatile float azimuth, tilt, zoom;
    private volatile int layer;
    private volatile boolean upper;
    private FloatBuffer grid;

    TraceView(Context c, Toolpath trace) {
        super(c);
        this.trace = trace;
        layer = trace.layers();
        resetAngles();
        setEGLContextClientVersion(2);
        setPreserveEGLContextOnPause(true);
        setRenderer(this);
        setRenderMode(RENDERMODE_WHEN_DIRTY);
        scale =
                new ScaleGestureDetector(
                        c,
                        new ScaleGestureDetector.SimpleOnScaleGestureListener() {
                            @Override
                            public boolean onScale(ScaleGestureDetector detector) {
                                zoom =
                                        Math.min(
                                                25f,
                                                Math.max(.36f, zoom * detector.getScaleFactor()));
                                requestRender();
                                return true;
                            }
                        });
        setContentDescription("3D 刀路，拖动旋转，双指缩放");
    }

    private void resetAngles() {
        zoom = 1;
        tilt = .61f;
        azimuth = -.92f;
    }

    void reset() {
        resetAngles();
        requestRender();
    }

    void show(int n, boolean ghost) {
        layer = n;
        upper = ghost;
        requestRender();
    }

    @Override
    public boolean performClick() {
        super.performClick();
        return true;
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        scale.onTouchEvent(e);
        int action = e.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) getParent().requestDisallowInterceptTouchEvent(true);
        if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL)
            getParent().requestDisallowInterceptTouchEvent(false);
        if (action == MotionEvent.ACTION_MOVE
                && e.getPointerCount() == 1
                && !scale.isInProgress()) {
            azimuth -= (e.getX() - px) * 4f / getWidth();
            tilt = Math.min(1.56f, Math.max(.03f, tilt + (e.getY() - py) * 3.2f / getHeight()));
            requestRender();
        }
        int i = action == MotionEvent.ACTION_POINTER_UP && e.getActionIndex() == 0 ? 1 : 0;
        px = e.getX(i);
        py = e.getY(i);
        if (action == MotionEvent.ACTION_UP) performClick();
        return true;
    }

    private int shader(int type, String code) {
        int handle = glCreateShader(type);
        glShaderSource(handle, code);
        glCompileShader(handle);
        return handle;
    }

    @Override
    public void onSurfaceCreated(GL10 gl, EGLConfig config) {
        glClearColor(.958f, .97f, .995f, 1);
        glEnable(GL_DEPTH_TEST);
        glDepthFunc(GL_LEQUAL);
        glEnable(GL_BLEND);
        glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        program = glCreateProgram();
        int vert =
                shader(
                        GL_VERTEX_SHADER,
                        "attribute vec3 p;attribute float light;uniform mat4 m;uniform vec2"
                            + " base;varying float z;void"
                            + " main(){z=.4+.73*light+.25*clamp((p.z-base.x)/base.y+0.5,0.0,1.0);gl_Position=m*vec4(p,1.0);}");
        int frag =
                shader(
                        GL_FRAGMENT_SHADER,
                        "precision mediump float;uniform vec4 c;varying float z;void"
                                + " main(){gl_FragColor=vec4(c.rgb*(c.b>0.8 && c.r<0.25 ? z :"
                                + " 1.0),c.a);}");
        glAttachShader(program, vert);
        glAttachShader(program, frag);
        glLinkProgram(program);
        glDeleteShader(vert);
        glDeleteShader(frag);
        position = glGetAttribLocation(program, "p");
        light = glGetAttribLocation(program, "light");
        transform = glGetUniformLocation(program, "m");
        color = glGetUniformLocation(program, "c");
        base = glGetUniformLocation(program, "base");
        float step = trace.diameter / 12;
        float x = trace.center[0], y = trace.center[1], r = 12 * step;
        grid =
                ByteBuffer.allocateDirect(25 * 12 * 4)
                        .order(ByteOrder.nativeOrder())
                        .asFloatBuffer();
        for (int n = -12; n <= 12; n++) {
            float shift = n * step;
            grid.put(
                    new float[] {
                        x - r, y + shift, 0, x + r, y + shift, 0, x + shift, y - r, 0, x + shift,
                        y + r, 0
                    });
        }
        gridCount = grid.position() / 3;
        grid.flip();
    }

    @Override
    public void onSurfaceChanged(GL10 gl, int w, int h) {
        glViewport(0, 0, w, h);
        aspect = w / (float) Math.max(h, 1);
    }

    @Override
    public void onDrawFrame(GL10 gl) {
        glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        glUseProgram(program);
        float span = trace.diameter * .56f / zoom,
                w = span * Math.max(aspect, 1f),
                h = span * Math.max(1 / aspect, 1f);
        Matrix.orthoM(projection, 0, -w, w, -h, h, .001f, trace.diameter * 7);
        float x = trace.center[0], y = trace.center[1], z = trace.center[2], r = trace.diameter * 3;
        float d = r * (float) Math.cos(tilt);
        Matrix.setLookAtM(
                view,
                0,
                x + d * (float) Math.cos(azimuth),
                y + d * (float) Math.sin(azimuth),
                z + r * (float) Math.sin(tilt),
                x,
                y,
                z,
                0,
                0,
                1);
        Matrix.multiplyMM(matrix, 0, projection, 0, view, 0);
        glUniformMatrix4fv(transform, 1, false, matrix, 0);
        glUniform2f(base, z, trace.diameter);
        glEnableVertexAttribArray(position);
        glVertexAttribPointer(position, 3, GL_FLOAT, false, 0, grid);
        glUniform4f(color, .83f, .88f, .94f, 1);
        glDrawArrays(GL_LINES, 0, gridCount);
        glVertexAttribPointer(position, 3, GL_FLOAT, false, 0, trace.points);
        glEnableVertexAttribArray(light);
        glVertexAttribPointer(light, 1, GL_UNSIGNED_BYTE, true, 0, trace.shade);
        int i = layer, start = trace.offsets[i - 1], end = trace.offsets[i];
        glUniform4f(color, .085f, .35f, .88f, 1f);
        glDrawArrays(GL_LINES, 0, start);
        glDisableVertexAttribArray(light);
        glUniform4f(color, 1f, .33f, .025f, 1);
        glLineWidth(2f);
        glDrawArrays(GL_LINES, start, end - start);
        glLineWidth(1f);
        if (upper) {
            glDepthMask(false);
            glUniform4f(color, .38f, .52f, .68f, .13f);
            glDrawArrays(GL_LINES, end, trace.offsets[trace.layers()] - end);
            glDepthMask(true);
        }
        glDisableVertexAttribArray(position);
    }
}
