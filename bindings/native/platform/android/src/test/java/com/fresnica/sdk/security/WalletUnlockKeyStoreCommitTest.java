package com.fresnica.sdk.security;

import android.content.SharedPreferences;
import java.io.IOException;
import java.lang.reflect.Proxy;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;

/** JVM check of the production commit helper with fabricated wrapped records only. */
public final class WalletUnlockKeyStoreCommitTest {
    private static final class Store {
        final Map<String, String> values = new HashMap<>();
        int commits;
        final boolean failInitialWrite;

        Store(boolean failInitialWrite) {
            this.failInitialWrite = failInitialWrite;
            values.put("signer.a", "original-a");
            values.put("other", "untouched");
        }

        SharedPreferences preferences() {
            return (SharedPreferences) Proxy.newProxyInstance(getClass().getClassLoader(),
                new Class<?>[] {SharedPreferences.class}, (receiver, method, args) -> {
                    if (method.getName().equals("getAll")) return new HashMap<>(values);
                    if (method.getName().equals("getString")) return values.getOrDefault(args[0], (String) args[1]);
                    if (!method.getName().equals("edit")) throw new AssertionError(method.getName());
                    Map<String, String> pending = new HashMap<>();
                    return Proxy.newProxyInstance(getClass().getClassLoader(),
                        new Class<?>[] {SharedPreferences.Editor.class}, (editor, operation, parameters) -> {
                            switch (operation.getName()) {
                                case "putString":
                                    pending.put((String) parameters[0], (String) parameters[1]);
                                    return editor;
                                case "remove":
                                    pending.put((String) parameters[0], null);
                                    return editor;
                                case "commit":
                                    commits++;
                                    pending.forEach((key, value) -> {
                                        if (value == null) values.remove(key);
                                        else values.put(key, value);
                                    });
                                    return !failInitialWrite || commits > 1;
                                default:
                                    throw new AssertionError(operation.getName());
                            }
                        });
                });
        }
    }

    public static void main(String[] args) throws Exception {
        Map<String, String> previous = new LinkedHashMap<>();
        previous.put("signer.a", "original-a");
        previous.put("signer.b", null);
        Map<String, String> staged = new LinkedHashMap<>();
        staged.put("signer.a", "updated-a");
        staged.put("signer.b", "new-b");

        require(WalletUnlockKeyStore.mayInitializeReviewedDomain(new HashMap<>()), "fresh install can enroll");
        Map<String, String> occupied = new HashMap<>();
        occupied.put("active_alias", "unavailable-alias");
        require(!WalletUnlockKeyStore.mayInitializeReviewedDomain(occupied), "unavailable existing alias is not absent");
        occupied.clear();
        occupied.put("signer.a", "orphaned-wrapped-key");
        require(!WalletUnlockKeyStore.mayInitializeReviewedDomain(occupied), "do not discard orphaned signer rows");

        for (boolean fresh : new boolean[]{true, false}) {
            Store domain = new Store(true);
            if (fresh) domain.values.remove("signer.a");
            else domain.values.put("active_alias", "old");
            Map<String, String> before = new HashMap<>(domain.values);
            try {
                WalletUnlockKeyStore.commitDomainRecords(domain.preferences(), "discarded");
                throw new AssertionError("failed domain commit accepted");
            } catch (IOException expected) {
                require(domain.commits == 2 && before.equals(domain.values), "restore exact domain snapshot");
                require(WalletUnlockKeyStore.mayInitializeReviewedDomain(domain.values) == fresh,
                        "only a failed first install allows fresh retry");
            }
            WalletUnlockKeyStore.commitDomainRecords(domain.preferences(), "retry");
            require("retry".equals(domain.values.get("active_alias")) && !domain.values.containsKey("signer.a")
                    && "untouched".equals(domain.values.get("other")), "domain retry");
        }

        Store success = new Store(false);
        WalletUnlockKeyStore.commitRecords(success.preferences(), previous, staged);
        require(success.commits == 1 && success.values.size() == 3 &&
                "updated-a".equals(success.values.get("signer.a")) &&
                "new-b".equals(success.values.get("signer.b")) &&
                "untouched".equals(success.values.get("other")), "one atomic commit");

        Store failure = new Store(true);
        try {
            WalletUnlockKeyStore.commitRecords(failure.preferences(), previous, staged);
            throw new AssertionError("write failure must be reported");
        } catch (IOException expected) {
            require(failure.commits == 2 && failure.values.size() == 2 &&
                    "original-a".equals(failure.values.get("signer.a")) &&
                    !failure.values.containsKey("signer.b") &&
                    "untouched".equals(failure.values.get("other")), "rollback original rows");
        }
        String previousReceipt = WalletUnlockKeyStore.computeReviewedEnrollmentReceipt("domain-a", success.values);
        require(previousReceipt.matches("[a-f0-9]{64}"), "opaque receipt");
        require(previousReceipt.equals(WalletUnlockKeyStore.computeReviewedEnrollmentReceipt(
                "domain-a", new java.util.TreeMap<>(success.values))), "stable across reloading rows");
        require(!previousReceipt.equals(WalletUnlockKeyStore.computeReviewedEnrollmentReceipt(
                "domain-b", success.values)), "domain rotation retires consent");
        require(!previousReceipt.equals(WalletUnlockKeyStore.computeReviewedEnrollmentReceipt(
                "domain-a", failure.values)), "different inventory cannot inherit consent");
        System.out.println("WalletUnlockKeyStore: atomic commit, rollback and receipt checks passed");
    }

    private static void require(boolean condition, String label) {
        if (!condition) throw new AssertionError(label);
    }
}
