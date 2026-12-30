package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;

import android.graphics.*;
import android.view.*;
import android.widget.ImageView;

import org.json.*;

import java.io.*;
import java.util.*;
import java.util.function.Consumer;

final class PartMap extends ImageView {
    private final MainActivity a;
    private Consumer<String> pick;
    private Set<String> marks = new HashSet<>();
    private int[] mask;
    private final Map<Integer, String> ids = new HashMap<>();
    private Bitmap top;
    private String hit;

    PartMap(android.content.Context context) {
        super(context);
        this.a = (MainActivity) context;
        setScaleType(ScaleType.FIT_CENTER);
        setBackground(a.surface(Page.BG, 0, 12));
        setContentDescription("当前盘俯视图");
    }

    void load(Dock api, String path, JSONObject plate, Consumer<String> handler) {
        String url = path + "/selection";
        pick = handler;
        a.io.execute(
                () -> {
                    try {
                        JSONArray pairs = api.array(url + "/index");
                        Set<String> valid = new HashSet<>();
                        for (JSONObject p : list(plate, "objects")) valid.add(req(p, "id"));
                        for (int i = 0; i < pairs.length(); i++) {
                            JSONArray pair = pairs.getJSONArray(i);
                            String value = pair.getString(1);
                            if (!valid.contains(value) || ids.put(pair.getInt(0), value) != null)
                                throw new IOException();
                        }
                        Bitmap main = api.image(url + "/top"), overlay = api.image(url + "/pick");
                        int w = main.getWidth(), h = main.getHeight();
                        if (w != overlay.getWidth() || h != overlay.getHeight())
                            throw new IOException();
                        int[] pixels = new int[w * h], image = new int[w * h];
                        overlay.getPixels(pixels, 0, w, 0, 0, w, h);
                        main.getPixels(image, 0, w, 0, 0, w, h);
                        Set<Integer> colors = new HashSet<>();
                        int x1 = w, y1 = h, x2 = -1, y2 = -1;
                        for (int i = 0; i < pixels.length; i++) {
                            int c = pixels[i];
                            if (Color.alpha(c) == 0) {
                                pixels[i] = 0;
                                continue;
                            }
                            int key = Color.red(c) | (Color.green(c) << 8) | (Color.blue(c) << 16);
                            if (Color.alpha(c) != 255
                                    || Color.alpha(image[i]) == 0
                                    || !ids.containsKey(key)) throw new IOException();
                            pixels[i] = key;
                            colors.add(key);
                            int x = i % w, y = i / w;
                            x1 = Math.min(x1, x);
                            x2 = Math.max(x2, x);
                            y1 = Math.min(y1, y);
                            y2 = Math.max(y2, y);
                        }
                        if (colors.size() != ids.size() || x2 < x1 || y2 < y1)
                            throw new IOException();
                        int cropW = x2 - x1 + 1, cropH = y2 - y1 + 1;
                        Bitmap crop = Bitmap.createBitmap(main, x1, y1, cropW, cropH);
                        int[] keys = new int[cropW * cropH];
                        for (int y = 0; y < cropH; y++)
                            System.arraycopy(pixels, (y1 + y) * w + x1, keys, y * cropW, cropW);
                        a.runOnUiThread(
                                () -> {
                                    if (!isAttachedToWindow()) return;
                                    mask = keys;
                                    top = crop;
                                    setClickable(true);
                                    highlight();
                                });
                    } catch (IOException | JSONException | IllegalArgumentException invalid) {
                        a.runOnUiThread(
                                () -> {
                                    if (!isAttachedToWindow()) return;
                                    setContentDescription("原盘缩略图，请从清单选择零件");
                                    if (plate.optBoolean("thumbnail")) a.photo(this, path + ".png");
                                    else setVisibility(GONE);
                                });
                    }
                });
    }

    void select(Set<String> selected) {
        marks = new HashSet<>();
        for (String item : selected) marks.add(item.split(":")[0]);
        if (top != null) highlight();
    }

    private void highlight() {
        if (marks.isEmpty()) {
            setImageBitmap(top);
            return;
        }
        int w = top.getWidth(), h = top.getHeight();
        int[] image = new int[w * h];
        top.getPixels(image, 0, w, 0, 0, w, h);
        for (int i = 0; i < image.length; i++)
            if (marks.contains(ids.get(mask[i]))) image[i] = 0xff205ce1;
        setImageBitmap(Bitmap.createBitmap(image, w, h, Bitmap.Config.ARGB_8888));
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        if (top == null) return false;
        if (e.getActionMasked() == MotionEvent.ACTION_UP) {
            Matrix m = new Matrix();
            if (!getImageMatrix().invert(m)) return false;
            float[] pt = {e.getX(), e.getY()};
            m.mapPoints(pt);
            int x = (int) pt[0], y = (int) pt[1];
            if (x >= 0 && y >= 0 && x < top.getWidth() && y < top.getHeight()) {
                hit = ids.get(mask[y * top.getWidth() + x]);
                return performClick();
            }
        }
        return true;
    }

    @Override
    public boolean performClick() {
        super.performClick();
        if (hit != null) {
            pick.accept(hit);
            hit = null;
        }
        return true;
    }
}
