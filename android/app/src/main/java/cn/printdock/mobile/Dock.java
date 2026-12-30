package cn.printdock.mobile;

import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.util.Base64;

import org.json.*;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.UUID;
import java.util.zip.GZIPInputStream;

final class Dock {
    final String server;
    private final String authorization;
    volatile String grant;

    Dock(String server, String password) throws Files.Problem {
        this.server = origin(server);
        authorization =
                "Basic "
                        + Base64.encodeToString(
                                ("operator:" + password).getBytes(StandardCharsets.UTF_8),
                                Base64.NO_WRAP);
    }

    static String origin(String input) throws Files.Problem {
        String raw = input.trim();
        if (BuildConfig.DEBUG && !BuildConfig.SITE.isEmpty() && BuildConfig.SITE.equals(raw))
            return raw;
        if (!raw.contains("://")) raw = "https://" + raw;
        try {
            URI u = new URI(raw);
            if ("https".equalsIgnoreCase(u.getScheme())
                    && u.getHost() != null
                    && u.getRawUserInfo() == null
                    && (u.getPort() == -1 || u.getPort() == 443)
                    && u.getRawQuery() == null
                    && u.getRawFragment() == null
                    && (u.getRawPath().isEmpty()
                            || u.getRawPath().equals("/")
                            || u.getRawPath().equals("/android.apk")))
                return "https://" + u.getHost().toLowerCase(java.util.Locale.ROOT);
        } catch (URISyntaxException bad) {
            throw new Files.Problem("服务器地址格式不正确");
        }
        throw new Files.Problem("请填写服务器的 HTTPS 地址，不要包含账号、参数或其他路径。");
    }

    private HttpURLConnection open(String path, String method) throws IOException {
        if (!path.startsWith("/api/") || path.contains("\\") || path.contains("#"))
            throw new Files.Problem("请求地址不正确");
        HttpURLConnection c = Files.connection(new URL(server + path));
        c.setRequestMethod(method);
        c.setRequestProperty("Authorization", authorization);
        c.setRequestProperty("Origin", server);
        String token = grant;
        if (token != null) c.setRequestProperty("X-PrintDock-Mobile", token);
        c.setRequestProperty("Accept-Encoding", "gzip");
        if (path.endsWith("/build")) c.setReadTimeout(720000);
        if (path.endsWith("/print")) c.setReadTimeout(600000);
        return c;
    }

    private InputStream stream(HttpURLConnection c) throws IOException {
        Files.success(c);
        InputStream in = c.getInputStream();
        return "gzip".equalsIgnoreCase(c.getContentEncoding()) ? new GZIPInputStream(in) : in;
    }

    private static void body(HttpURLConnection c, JSONObject value) throws IOException {
        byte[] b = (value == null ? "null" : value.toString()).getBytes(StandardCharsets.UTF_8);
        c.setDoOutput(true);
        c.setRequestProperty("Content-Type", "application/json");
        c.setFixedLengthStreamingMode(b.length);
        try (OutputStream out = c.getOutputStream()) {
            out.write(b);
        }
    }

    private String read(HttpURLConnection c) throws IOException {
        try (InputStream in = stream(c);
                ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            Files.copy(in, out, 24L << 20);
            return out.toString("UTF-8");
        }
    }

    JSONObject call(String path, String method, JSONObject data) throws Exception {
        HttpURLConnection c = open(path, method);
        try {
            if (method.equals("POST") || method.equals("PUT")) body(c, data);
            return new JSONObject(read(c));
        } finally {
            c.disconnect();
        }
    }

    JSONObject get(String path) throws Exception {
        return call(path, "GET", null);
    }

    JSONObject post(String path, JSONObject data) throws Exception {
        return call(path, "POST", data);
    }

    JSONArray array(String path) throws IOException, JSONException {
        HttpURLConnection c = open(path, "GET");
        try {
            return new JSONArray(read(c));
        } finally {
            c.disconnect();
        }
    }

    JSONObject dashboard() throws Exception {
        JSONObject d = get("/api/dashboard");
        d.getJSONArray("printers");
        d.getBoolean("remote");
        if (d.getBoolean("remote")) grant = null;
        return d;
    }

    JSONObject library() throws Exception {
        JSONObject lib = get("/api/library");
        lib.getJSONArray("files");
        lib.getJSONArray("jobs");
        lib.getJSONArray("presets");
        return lib;
    }

    Bitmap image(String path) throws IOException {
        HttpURLConnection c = open(path, "GET");
        try (InputStream in = stream(c);
                ByteArrayOutputStream buf = new ByteArrayOutputStream()) {
            Files.copy(in, buf, 16L << 20);
            return decode(buf.toByteArray());
        } finally {
            c.disconnect();
        }
    }

    static Bitmap decode(byte[] data) throws Files.Problem {
        BitmapFactory.Options o = new BitmapFactory.Options();
        o.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(data, 0, data.length, o);
        if (o.outWidth <= 0 || o.outHeight <= 0 || o.outWidth > 8192 || o.outHeight > 8192)
            throw new Files.Problem("图片尺寸无效");
        o.inJustDecodeBounds = false;
        o.inSampleSize = 1;
        while (Math.max(o.outHeight, o.outWidth) / o.inSampleSize > 1600) o.inSampleSize *= 2;
        Bitmap b = BitmapFactory.decodeByteArray(data, 0, data.length, o);
        if (b == null) throw new Files.Problem("无法解码图片");
        return b;
    }

    private void multipart(HttpURLConnection c, Files.Model m) throws IOException {
        String boundary = "PrintDock" + UUID.randomUUID().toString().replace("-", "");
        byte[] head =
                ("--"
                                + boundary
                                + "\r\nContent-Disposition: form-data; name=\"file\"; filename=\""
                                + Files.clean(m.name)
                                + "\"\r\nContent-Type: application/octet-stream\r\n\r\n")
                        .getBytes(StandardCharsets.UTF_8);
        byte[] end = ("\r\n--" + boundary + "--\r\n").getBytes(StandardCharsets.US_ASCII);
        c.setDoOutput(true);
        c.setRequestProperty("Content-Type", "multipart/form-data; boundary=" + boundary);
        c.setFixedLengthStreamingMode(head.length + m.file.length() + end.length);
        try (InputStream in = new FileInputStream(m.file);
                OutputStream out = new BufferedOutputStream(c.getOutputStream())) {
            out.write(head);
            Files.copy(in, out, Files.MAX);
            out.write(end);
        }
    }

    JSONObject importModel(Files.Model m) throws Exception {
        if (!Files.model(m.name)) throw new Files.Problem("请选择 3MF 或 STL 文件");
        HttpURLConnection c = open("/api/library/files", "POST");
        try {
            multipart(c, m);
            JSONObject entry = new JSONObject(read(c));
            if (!entry.getString("id").matches("[a-f0-9]{32}"))
                throw new Files.Problem("未返回有效工程编号");
            return entry;
        } finally {
            c.disconnect();
        }
    }

    Files.Model download(Screen a, String path) throws IOException {
        HttpURLConnection c = open(path, "GET");
        try (InputStream in = stream(c)) {
            String name =
                    Files.filename(
                            server + path,
                            c.getHeaderField("Content-Disposition"),
                            c.getContentType());
            return new Files.Model(name, Files.store(a, in, c.getContentLengthLong(), 512L << 20));
        } finally {
            c.disconnect();
        }
    }

    Toolpath trace(String path, boolean post, Files.Model model) throws Exception {
        HttpURLConnection c = open(path, post ? "POST" : "GET");
        try {
            if (model != null) multipart(c, model);
            else if (post) body(c, null);
            try (InputStream in = stream(c)) {
                return new Toolpath(in);
            }
        } finally {
            c.disconnect();
        }
    }
}
