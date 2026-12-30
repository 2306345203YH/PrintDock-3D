package cn.printdock.mobile;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyStore;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

// A saved login is optional, local to this app install and bound to its exact server origin.
final class Vault {
    private final SharedPreferences prefs;
    private static final String NAME = "printdock-login-v1";

    Vault(Context ctx) {
        prefs = ctx.getSharedPreferences(NAME, Context.MODE_PRIVATE);
    }

    private SecretKey key(boolean create) throws GeneralSecurityException, IOException {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        if (ks.containsAlias(NAME)) return (SecretKey) ks.getKey(NAME, null);
        if (!create) throw new GeneralSecurityException("登录已失效");
        KeyGenerator gen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        gen.init(
                new KeyGenParameterSpec.Builder(
                                NAME, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                        .build());
        return gen.generateKey();
    }

    void clear() {
        prefs.edit().clear().apply();
    }

    String server() {
        return prefs.getString("server", BuildConfig.SITE);
    }

    void address(String site) {
        prefs.edit().clear().putString("server", site).apply();
    }

    void store(String site, String pass) throws GeneralSecurityException, IOException {
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(Cipher.ENCRYPT_MODE, key(true));
        c.updateAAD(site.getBytes(StandardCharsets.UTF_8));
        byte[] data = c.doFinal(pass.getBytes(StandardCharsets.UTF_8));
        prefs.edit()
                .putString("server", site)
                .putString("iv", Base64.encodeToString(c.getIV(), Base64.NO_WRAP))
                .putString("data", Base64.encodeToString(data, Base64.NO_WRAP))
                .apply();
    }

    String read() throws GeneralSecurityException, IOException {
        if (!prefs.contains("data") || !prefs.contains("server")) return null;
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(
                Cipher.DECRYPT_MODE,
                key(false),
                new GCMParameterSpec(
                        128, Base64.decode(prefs.getString("iv", null), Base64.NO_WRAP)));
        c.updateAAD(server().getBytes(StandardCharsets.UTF_8));
        return new String(
                c.doFinal(Base64.decode(prefs.getString("data", null), Base64.NO_WRAP)),
                StandardCharsets.UTF_8);
    }
}
