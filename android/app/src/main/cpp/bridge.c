// The C ABI of okp-ffi for Kotlin (Native.kt). Text crosses as UTF-8 bytes, because a
// JNI string is not UTF-8. Nothing here is logged: the documents can hold a credential,
// a pairing code or a media address.
#include <jni.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "okp_core.h"

#define EXPORT(result, name) \
    JNIEXPORT result JNICALL Java_com_befeast_okplayer_tv_Native_##name
#define HANDLE(type, value) ((type *)(intptr_t)(value))

static JavaVM *machine;
static jclass native_class;
static jmethodID wake_method;

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {
    (void)reserved;
    JNIEnv *env;
    if ((*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6) != JNI_OK) return JNI_ERR;
    jclass found = (*env)->FindClass(env, "com/befeast/okplayer/tv/Native");
    if (!found) return JNI_ERR;
    native_class = (*env)->NewGlobalRef(env, found);
    wake_method = (*env)->GetStaticMethodID(env, native_class, "wake", "()V");
    if (!native_class || !wake_method) return JNI_ERR;
    machine = vm;
    return JNI_VERSION_1_6;
}

/// A copy with a terminating nul, to free. Null for null.
static char *copy_in(JNIEnv *env, jbyteArray bytes) {
    if (!bytes) return NULL;
    jsize length = (*env)->GetArrayLength(env, bytes);
    char *text = malloc((size_t)length + 1);
    if (!text) return NULL;
    (*env)->GetByteArrayRegion(env, bytes, 0, length, (jbyte *)text);
    text[length] = 0;
    return text;
}

static jbyteArray copy_out(JNIEnv *env, const char *text) {
    if (!text) return NULL;
    jsize length = (jsize)strlen(text);
    jbyteArray bytes = (*env)->NewByteArray(env, length);
    if (bytes) (*env)->SetByteArrayRegion(env, bytes, 0, length, (const jbyte *)text);
    return bytes;
}

/// Takes over a string that the core allocated.
static jbyteArray take(JNIEnv *env, char *text) {
    jbyteArray bytes = copy_out(env, text);
    okp_string_free(text);
    return bytes;
}

/// Runs on a server thread and only schedules a drain.
static void wake(void *context) {
    (void)context;
    JNIEnv *env;
    int attached = (*machine)->GetEnv(machine, (void **)&env, JNI_VERSION_1_6) == JNI_OK;
    if (!attached && (*machine)->AttachCurrentThread(machine, &env, NULL) != JNI_OK) return;
    (*env)->CallStaticVoidMethod(env, native_class, wake_method);
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    if (!attached) (*machine)->DetachCurrentThread(machine);
}

EXPORT(jlong, jellyfinNew)(JNIEnv *env, jclass self) {
    (void)env, (void)self;
    return (jlong)(intptr_t)okp_jellyfin_new();
}

EXPORT(jbyteArray, jellyfinAhead)(JNIEnv *env, jclass self, jlong client, jbyteArray request) {
    (void)self;
    char *text = copy_in(env, request);
    char *reply = okp_jellyfin_ahead(HANDLE(OkpJellyfin, client), text);
    free(text);
    return take(env, reply);
}

EXPORT(jbyteArray, jellyfinRequest)(JNIEnv *env, jclass self, jlong client, jbyteArray request) {
    (void)self;
    char *text = copy_in(env, request);
    char *reply = okp_jellyfin_request(HANDLE(OkpJellyfin, client), text);
    free(text);
    return take(env, reply);
}

EXPORT(jlong, remoteNew)(JNIEnv *env, jclass self, jbyteArray config) {
    (void)self;
    char *text = copy_in(env, config);
    OkpRemote *remote = okp_remote_new(text);
    free(text);
    if (remote) okp_remote_set_wakeup(remote, wake, NULL);
    return (jlong)(intptr_t)remote;
}

/// Null when it listens, or one sentence for the user.
EXPORT(jbyteArray, remoteStart)(JNIEnv *env, jclass self, jlong remote) {
    (void)self;
    char problem[512] = {0};
    if (okp_remote_start(HANDLE(OkpRemote, remote), problem, sizeof problem)) return NULL;
    return copy_out(env, problem);
}

EXPORT(void, remoteStop)(JNIEnv *env, jclass self, jlong remote) {
    (void)env, (void)self;
    okp_remote_stop(HANDLE(OkpRemote, remote));
}

EXPORT(jbyteArray, remoteStatus)(JNIEnv *env, jclass self, jlong remote) {
    (void)self;
    return take(env, okp_remote_status(HANDLE(OkpRemote, remote)));
}

EXPORT(jboolean, remotePublish)(JNIEnv *env, jclass self, jlong remote, jbyteArray state) {
    (void)self;
    char *text = copy_in(env, state);
    bool taken = okp_remote_publish(HANDLE(OkpRemote, remote), text);
    free(text);
    return taken;
}

EXPORT(jboolean, remoteSetPresence)(JNIEnv *env, jclass self, jlong remote, jbyteArray presence) {
    (void)self;
    char *text = copy_in(env, presence);
    bool taken = okp_remote_set_presence(HANDLE(OkpRemote, remote), text);
    free(text);
    return taken;
}

EXPORT(void, remoteSetJellyfin)(JNIEnv *env, jclass self, jlong remote, jlong client) {
    (void)env, (void)self;
    okp_remote_set_jellyfin(HANDLE(OkpRemote, remote), HANDLE(OkpJellyfin, client));
}

EXPORT(void, remoteCancelPairing)(JNIEnv *env, jclass self, jlong remote, jbyteArray pairing) {
    (void)self;
    char *text = copy_in(env, pairing);
    okp_remote_cancel_pairing(HANDLE(OkpRemote, remote), text);
    free(text);
}

EXPORT(jbyteArray, remotePhones)(JNIEnv *env, jclass self, jlong remote) {
    (void)self;
    return take(env, okp_remote_phones(HANDLE(OkpRemote, remote)));
}

/// Null when it is done, or one sentence for the user.
EXPORT(jbyteArray, remoteRemovePhone)(JNIEnv *env, jclass self, jlong remote, jbyteArray phone) {
    (void)self;
    char *text = copy_in(env, phone);
    char *problem = okp_remote_remove_phone(HANDLE(OkpRemote, remote), text);
    free(text);
    return take(env, problem);
}

EXPORT(jbyteArray, remoteDrain)(JNIEnv *env, jclass self, jlong remote) {
    (void)self;
    return take(env, okp_remote_drain_events(HANDLE(OkpRemote, remote)));
}
