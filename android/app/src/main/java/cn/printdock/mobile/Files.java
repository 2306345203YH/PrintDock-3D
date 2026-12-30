package cn.printdock.mobile;

import android.content.*;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.webkit.CookieManager;

import org.json.JSONObject;

import java.io.*;
import java.net.*;
import java.util.*;
import java.util.regex.*;

import javax.net.ssl.SSLException;

final class Files {
    static final long MAX = 256L << 20;

    static final class Model {
        final String name;
        final File file;

        Model(String name, File file) {
            this.name = name;
            this.file = file;
        }
    }

    static final class Problem extends IOException {
        Problem(String message) {
            super(message);
        }
    }

    static String message(Exception error) {
        if (error instanceof Problem) return error.getMessage();
        if (error instanceof org.json.JSONException || error instanceof IllegalArgumentException)
            return "服务返回的数据格式不匹配，请更新电脑端。";
        if (error instanceof SSLException) return "HTTPS 证书验证失败。请检查手机时间和服务器证书。";
        if (error instanceof UnknownHostException) return "无法解析网站地址，请检查网络。";
        if (error instanceof SocketTimeoutException) return "连接超时，请检查网络和电脑上的 PrintDock。";
        if (error instanceof java.util.zip.ZipException) return "压缩包损坏或不受支持，请重新下载。";
        if (error instanceof SecurityException) return "没有文件访问权限，请通过系统文件选择器重新选择。";
        if (error instanceof java.security.GeneralSecurityException) return "系统密钥不可用，请取消记住密码后重新登录。";
        return "无法读取文件或连接服务，请检查网络、文件和可用空间。";
    }

    static boolean model(String name) {
        String lower = name.toLowerCase(Locale.ROOT);
        return lower.endsWith(".3mf") || lower.endsWith(".stl");
    }

    static String clean(String name) throws Problem {
        if (name == null) throw new Problem("文件没有名称，请下载后从本地选择。");
        name =
                name.replaceAll("[\\p{Cntrl}\\\\/:*?\"<>|\\u202a-\\u202e\\u2066-\\u2069]", "_")
                        .trim();
        if (name.length() > 180) name = name.substring(name.length() - 180);
        if (name.isEmpty() || name.equals(".") || name.equals("..")) throw new Problem("文件名无效");
        return name;
    }

    static String filename(String url, String disposition, String mime) throws Problem {
        String name = null;
        if (disposition != null) {
            Matcher encoded =
                    Pattern.compile("(?i)filename\\*\\s*=\\s*UTF-8'[^']*'([^;]+)")
                            .matcher(disposition);
            Matcher plain =
                    Pattern.compile("(?i)filename\\s*=\\s*(?:\"([^\"]+)\"|([^;]+))")
                            .matcher(disposition);
            if (encoded.find()) name = Uri.decode(encoded.group(1).trim());
            else if (plain.find()) name = plain.group(1) != null ? plain.group(1) : plain.group(2);
        }
        Uri uri = Uri.parse(url);
        if (name == null && uri.isHierarchical()) name = uri.getLastPathSegment();
        if (name != null && name.contains("/")) name = name.substring(name.lastIndexOf('/') + 1);
        if (name == null || name.isEmpty()) name = "model";
        if (!model(name) && mime != null) {
            if (mime.contains("3mf") || mime.contains("3dmanufacturing")) name += ".3mf";
            else if (mime.contains("stl") || mime.contains("sla")) name += ".stl";
            else if (mime.contains("zip") && !name.toLowerCase(Locale.ROOT).endsWith(".zip"))
                name += ".zip";
        }
        return clean(name);
    }

    static long copy(InputStream in, OutputStream out, long max) throws IOException {
        byte[] buf = new byte[65536];
        long total = 0;
        for (int count; (count = in.read(buf)) != -1; ) {
            total += count;
            if (total > max) throw new Problem("文件超过允许大小，请选择较小的文件。");
            if (Thread.currentThread().isInterrupted()) throw new InterruptedIOException();
            out.write(buf, 0, count);
        }
        if (total == 0) throw new Problem("文件为空，请重新选择");
        return total;
    }

    static File store(Context context, InputStream in, long size, long limit) throws IOException {
        if (size > limit) throw new Problem("文件过大，模型导入上限为 256 MB。");
        File temp = File.createTempFile("dock-", ".part", context.getCacheDir());
        boolean ok = false;
        try (OutputStream out = new BufferedOutputStream(new FileOutputStream(temp))) {
            long copied = copy(in, out, limit);
            if (size >= 0 && copied != size) throw new Problem("下载不完整，请重试");
            ok = true;
            return temp;
        } finally {
            if (!ok) temp.delete();
        }
    }

    static Model fromUri(Context context, Uri uri) throws IOException {
        return fromUri(context, uri, false);
    }

    static Model fromUri(Context context, Uri uri, boolean toolpath) throws IOException {
        if (!"content".equals(uri.getScheme())) throw new Problem("请使用系统文件选择器选择模型。");
        ContentResolver resolver = context.getContentResolver();
        String name;
        try (Cursor c =
                resolver.query(
                        uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c == null || !c.moveToFirst()) throw new Problem("无法读取文件名");
            name = clean(c.getString(0));
        }
        if (toolpath) {
            if (!name.toLowerCase(Locale.ROOT).matches(".+\\.(gcode|3mf)"))
                throw new Problem("请选择文本 G-code 或已切片 3MF");
        } else if (!model(name) && !name.toLowerCase(Locale.ROOT).endsWith(".zip"))
            throw new Problem("支持 3MF、STL 和包含模型的 ZIP 文件。");
        try (InputStream in = resolver.openInputStream(uri)) {
            if (in == null) throw new Problem("无法打开模型");
            return new Model(name, store(context, in, -1, MAX));
        }
    }

    static HttpURLConnection connection(URL u) throws IOException {
        HttpURLConnection c = (HttpURLConnection) u.openConnection();
        c.setInstanceFollowRedirects(false);
        c.setConnectTimeout(18000);
        c.setReadTimeout(180000);
        c.setUseCaches(false);
        c.setRequestProperty("Accept-Encoding", "identity");
        return c;
    }

    static void success(HttpURLConnection c) throws IOException {
        int status = c.getResponseCode();
        if (status >= 200 && status < 300) return;
        if (status == 401) throw new Problem("网页登录密码不正确，请重新输入。");
        if (status == 502 || status == 504) throw new Problem("无法连接电脑，请确认 PrintDock 和远程隧道正在运行。");
        if (status == 413) throw new Problem("模型过大，最多可导入 256 MB。");
        if (c.getContentType() != null && c.getContentType().contains("application/json")) {
            try (InputStream input = c.getErrorStream()) {
                if (input != null) {
                    ByteArrayOutputStream data = new ByteArrayOutputStream();
                    copy(input, data, 16384);
                    JSONObject error = new JSONObject(data.toString("UTF-8"));
                    if (error.has("detail")) throw new Problem(error.getString("detail"));
                }
            } catch (org.json.JSONException ignored) {
                /* Use the HTTP status for malformed errors. */
            }
        }
        throw new Problem("服务请求失败（HTTP " + status + "）");
    }

    static boolean catalog(Uri u) {
        return u != null
                && "https".equals(u.getScheme())
                && u.getHost() != null
                && u.getUserInfo() == null
                && u.getEncodedAuthority() != null
                && !u.getEncodedAuthority().contains("\\")
                && (u.getPort() == -1 || u.getPort() == 443);
    }

    static Model download(
            Context ctx, String url, String name, String ua, String page, String excluded)
            throws IOException {
        URL next = new URL(url);
        for (int redirects = 0; redirects < 6; redirects++) {
            if (!catalog(Uri.parse(next.toString())) || next.getHost().equalsIgnoreCase(excluded))
                throw new Problem("仅允许 HTTPS 模型下载。");
            for (InetAddress addr : InetAddress.getAllByName(next.getHost())) {
                if (addr.isLoopbackAddress()
                        || addr.isAnyLocalAddress()
                        || addr.isLinkLocalAddress()
                        || addr.isSiteLocalAddress()
                        || addr.isMulticastAddress()) throw new Problem("请使用公开模型网站的 HTTPS 下载地址。");
            }
            HttpURLConnection c = connection(next);
            try {
                c.setRequestProperty("User-Agent", ua);
                if (page != null && catalog(Uri.parse(page)))
                    c.setRequestProperty(
                            "Referer", "https://" + Uri.parse(page).getEncodedAuthority() + "/");
                String cookie = CookieManager.getInstance().getCookie(next.toString());
                if (cookie != null) c.setRequestProperty("Cookie", cookie);
                int status = c.getResponseCode();
                if (status >= 300 && status < 400 && c.getHeaderField("Location") != null) {
                    next = new URL(next, c.getHeaderField("Location"));
                    continue;
                }
                String mime = c.getContentType();
                if (status != 200
                        || mime != null && (mime.contains("html") || mime.contains("json")))
                    throw new Problem("下载未返回模型。请在原网站登录并选择具体文件，或用系统浏览器下载后分享到 PrintDock。");
                String header = c.getHeaderField("Content-Disposition");
                String resolved = filename(next.toString(), header, mime);
                if (model(resolved)
                        || (!model(name) && resolved.toLowerCase(Locale.ROOT).endsWith(".zip")))
                    name = resolved;
                try (InputStream in = c.getInputStream()) {
                    return new Model(clean(name), store(ctx, in, c.getContentLengthLong(), MAX));
                }
            } finally {
                c.disconnect();
            }
        }
        throw new Problem("下载重定向过多，请回到模型页面重试。");
    }
}
