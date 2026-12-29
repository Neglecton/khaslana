/* libgit2 1.9.8 的 smart_protocol.c 发送 64 位 ID，却漏发 object-format。
 * 仅包装本次 SHA-256 push 的公开子传输，连接、证书、代理、鉴权和 pack 仍由原库处理。
 * 升级时核对首条命令的能力列表和一次写入约定，若上游已修复则移除适配。 */
#include <git2.h>
#include <git2/sys/transport.h>
#include <git2/sys/errors.h>
#include <git2/sys/credential.h>

extern int klado_git_http(git_smart_subtransport **out, git_transport *owner, void *param);

/* 通过原有智能传输回调查找真实仓库的凭据。字符串只借用到调用方释放凭据为止。 */
int klado_git_userpass(git_credential **out, git_transport *owner, const char *hint,
                       const char **user, const char **password)
{
    git_credential_userpass_plaintext *cred;
    int rc = git_transport_smart_credentials(out, owner, hint, GIT_CREDENTIAL_USERPASS_PLAINTEXT);
    if (rc) return rc;
    if (!*out || (*out)->credtype != GIT_CREDENTIAL_USERPASS_PLAINTEXT)
        return GIT_EAUTH;
    cred = (git_credential_userpass_plaintext *)*out;
    *user = cred->username;
    *password = cred->password;
    return 0;
}
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* GIT_PROXY_AUTO 没有公开的查询接口。复用项目锁定的静态 libgit2 的实际实现，
 * 让远端名、URL 前缀、空值、环境变量和 no_proxy 的优先级与两个 HTTP 后端一致。
 * 升级时须同时核对 src/util/net.h、src/libgit2/remote.h 和代理字符串所有权。 */
#if LIBGIT2_VERSION_NUMBER != 1090800
#error Review the libgit2 automatic proxy ABI before changing versions
#endif
typedef struct git_net_url {
    char *scheme, *host, *port, *path, *query, *fragment, *username, *password;
    unsigned int port_specified;
} git_net_url;
extern int git_net_url_parse(git_net_url *url, const char *str);
extern void git_net_url_dispose(git_net_url *url);
extern int git_remote__http_proxy(char **out, git_remote *remote, git_net_url *url);

int klado_http_proxy(git_buf *out, git_remote *remote, const char *actual_url)
{
    git_net_url url = { 0 };
    int result = git_net_url_parse(&url, actual_url);
    if (!result && (!url.scheme || !url.host || !url.port || !url.path))
        result = GIT_EINVALIDSPEC;
    if (!result) {
        /* 调用方提供全新 git_buf，返回的字符串由 git_buf_dispose 用同一分配器回收。 */
        result = git_remote__http_proxy(&out->ptr, remote, &url);
        if (out->ptr) out->size = strlen(out->ptr);
    }
    git_net_url_dispose(&url);
    /* 配置错误可能包含敏感值，不让线程复用时的下一次调用读到这些错误。 */
    if (result) git_error_clear();
    return result;
}

typedef struct {
    git_smart_subtransport base;
    git_smart_subtransport *inner;
    git_smart_subtransport_stream stream;
    git_smart_subtransport_stream *source;
    int first_command;
    int git_protocol;
} push_transport;

static int forward_read(git_smart_subtransport_stream *stream, char *data, size_t size, size_t *n)
{
    push_transport *t = (push_transport *)stream->subtransport;
    return t->source->read(t->source, data, size, n);
}

static int forward_write(git_smart_subtransport_stream *stream, const char *data, size_t size)
{
    static const char capability[] = " object-format=sha256";
    static const char digits[] = "0123456789abcdef";
    const size_t extra = sizeof(capability) - 1;
    push_transport *t = (push_transport *)stream->subtransport;
    size_t len = 0, i;
    char *packet;
    int result;

    if (!t->first_command || (size == 4 && !memcmp(data, "0000", 4)))
        return t->source->write(t->source, data, size);
    t->first_command = 0;
    if (size < 4 || size > SIZE_MAX - extra)
        goto invalid;
    for (i = 0; i < 4; ++i) {
        const char *p = (const char *)memchr(digits, data[i], 16);
        if (!p) goto invalid;
        len = len * 16 + (size_t)(p - digits);
    }
    if (len <= 4 || len > size || len + extra > 65520 || data[len - 1] != '\n' ||
        !memchr(data + 4, '\0', len - 4))
        goto invalid;
    packet = (char *)malloc(size + extra);
    if (!packet) {
        git_error_set_oom();
        return -1;
    }
    /* 只改首个 pkt-line，后面的命令、flush 和二进制数据保持原样。 */
    memcpy(packet, data, len - 1);
    memcpy(packet + len - 1, capability, extra);
    memcpy(packet + len - 1 + extra, data + len - 1, size - len + 1);
    for (i = 0; i < 4; ++i)
        packet[i] = digits[((len + extra) >> (12 - 4 * i)) & 15];
    result = t->source->write(t->source, packet, size + extra);
    free(packet);
    return result;
invalid:
    git_error_set_str(GIT_ERROR_NET, "Invalid Git receive-pack command packet");
    return -1;
}

static void release_stream(git_smart_subtransport_stream *stream)
{
    push_transport *t = (push_transport *)stream->subtransport;
    t->source->free(t->source);
    t->source = NULL;
}

static int action(git_smart_subtransport_stream **out, git_smart_subtransport *base,
                  const char *url, git_smart_service_t service)
{
    push_transport *t = (push_transport *)base;
    git_smart_subtransport_stream *source = NULL;
    int result = t->inner->action(&source, t->inner, url, service);
    if (result < 0) {
        /* 1.9.8 的 git.c 连接失败时尚未登记 current_stream。SSH 失败时已自行释放。 */
        if (t->git_protocol && service == GIT_SERVICE_RECEIVEPACK_LS && source)
            source->free(source);
        return result;
    }
    /* SSH 和 git:// 的公告与写入复用同一个流，HTTP 的 RPC 每次重新创建。 */
    t->source = source;
    t->first_command = service == GIT_SERVICE_RECEIVEPACK;
    *out = &t->stream;
    return 0;
}

static int close_transport(git_smart_subtransport *base)
{
    push_transport *t = (push_transport *)base;
    return t->inner->close(t->inner);
}

static void release_transport(git_smart_subtransport *base)
{
    push_transport *t = (push_transport *)base;
    t->inner->free(t->inner);
    free(t);
}

static int wrap(git_smart_subtransport **out, git_transport *owner, void *param)
{
    git_smart_subtransport_cb create = *(git_smart_subtransport_cb *)param;
    push_transport *t = (push_transport *)calloc(1, sizeof(*t));
    if (!t) {
        git_error_set_oom();
        return -1;
    }
    if (create(&t->inner, owner, NULL) < 0) {
        free(t);
        return -1;
    }
    t->git_protocol = create == git_smart_subtransport_git;
    t->base.action = action;
    t->base.close = close_transport;
    t->base.free = release_transport;
    t->stream.subtransport = &t->base;
    t->stream.read = forward_read;
    t->stream.write = forward_write;
    t->stream.free = release_stream;
    *out = &t->base;
    return 0;
}

/* libgit2 的所有回调共享一个 payload。只转发调用方注册的认证、证书和进度回调，
 * 逐引用回执直接按字节读取，避免 git2 0.21 在非 UTF-8 拒绝消息上 panic。 */
typedef struct {
    git_remote_callbacks original;
    const char *target;
    int protocol;
    int accepted;
    char *rejection;
} push_context;

static int credentials(git_credential **out, const char *url, const char *user, unsigned int allowed, void *payload)
{
    git_remote_callbacks *cb = &((push_context *)payload)->original;
    return cb->credentials(out, url, user, allowed, cb->payload);
}

static int certificate(git_cert *cert, int valid, const char *host, void *payload)
{
    git_remote_callbacks *cb = &((push_context *)payload)->original;
    return cb->certificate_check(cert, valid, host, cb->payload);
}

static int progress(const git_indexer_progress *stats, void *payload)
{
    git_remote_callbacks *cb = &((push_context *)payload)->original;
    return cb->transfer_progress(stats, cb->payload);
}

static int report(const char *ref, const char *status, void *payload)
{
    push_context *ctx = (push_context *)payload;
    if (strcmp(ctx->target, ref)) return 0;
    if (status) {
        size_t size = strlen(status) + 1;
        ctx->rejection = (char *)malloc(size);
        if (!ctx->rejection) {
            git_error_set_oom();
            return -1;
        }
        memcpy(ctx->rejection, status, size);
        return GIT_EUSER;
    }
    ctx->accepted = 1;
    return 0;
}

static int smart_push(git_transport **out, git_remote *owner, void *payload)
{
    git_smart_subtransport_cb create;
    git_smart_subtransport_definition def = { wrap, 0, &create };
    switch (((push_context *)payload)->protocol) {
    case 1: create = git_smart_subtransport_git; break;
    case 2: create = git_smart_subtransport_http; def.rpc = 1; break;
    case 3: create = git_smart_subtransport_ssh; break;
    /* 代理 HTTP 共用同一个子传输，只有 SHA-256 需要包装首包。 */
    case 4: create = klado_git_http; def.rpc = 1; break;
    case 5: def.callback = klado_git_http; def.rpc = 1; def.param = NULL; break;
    default: return GIT_EINVALIDSPEC;
    }
    return git_transport_smart(out, owner, &def);
}

/* uploaded 为 1 表示已确认，0 表示没有成功回执，-1 表示按引用拒绝。 */
int klado_push(git_remote *remote, char *refspec, git_push_options *options,
               int protocol, int *uploaded)
{
    git_strarray specs = { &refspec, 1 };
    git_remote_callbacks cb = GIT_REMOTE_CALLBACKS_INIT;
    push_context ctx = { 0 };
    const char *pushurl = git_remote_pushurl(remote);
    int result;
    /* 1.9.8 的 local_push 会用 fetch URL 重开仓库。仅覆盖当前句柄，不写配置。 */
    if (pushurl && git_remote_set_instance_url(remote, pushurl) < 0) return -1;
    ctx.original = options->callbacks;
    ctx.target = strrchr(refspec, ':');
    if (!ctx.target) return GIT_EINVALIDSPEC;
    ctx.target++;
    ctx.protocol = protocol;
    cb.payload = &ctx;
    if (ctx.original.credentials) cb.credentials = credentials;
    if (ctx.original.certificate_check) cb.certificate_check = certificate;
    if (ctx.original.transfer_progress) cb.transfer_progress = progress;
    if (protocol) cb.transport = smart_push;
    cb.push_update_reference = report;
    options->callbacks = cb;
    result = git_remote_upload(remote, &specs, options);
    if (!result && ctx.accepted) {
        *uploaded = 1;
        result = git_remote_update_tips(remote, &cb, 0, GIT_REMOTE_DOWNLOAD_TAGS_UNSPECIFIED, NULL);
    }
    git_remote_disconnect(remote);
    options->callbacks = ctx.original;
    if (ctx.rejection) {
        *uploaded = -1;
        git_error_set_str(GIT_ERROR_NET, ctx.rejection);
        free(ctx.rejection);
        return GIT_EUSER;
    }
    return result;
}
