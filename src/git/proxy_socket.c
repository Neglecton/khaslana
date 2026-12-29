/* 1.9.8 的 SSH 后端从 git_socket_stream 直接取系统句柄交给 libssh2。
 * 升级时同时核对 streams/socket.h、socket.c 和 transports/ssh_libssh2.c。 */
#include <git2.h>
#ifdef _MSC_VER
#include <BaseTsd.h>
typedef SSIZE_T ssize_t;
#else
#include <sys/types.h>
#endif
#include <git2/sys/stream.h>
#include <git2/sys/errors.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if LIBGIT2_VERSION_NUMBER != 1090800
#error Review the libgit2 socket stream ABI before changing versions
#endif

#ifdef _WIN32
typedef uintptr_t native_socket;
#else
typedef int native_socket;
#endif

typedef struct {
    git_stream base;
    char *host, *port;
    native_socket socket;
} socket_stream;

extern int git_socket_stream_new(git_stream **out, const char *host, const char *port);
extern int git_stream_registry_lookup(git_stream_registration *out, git_stream_t type);
extern int git_socket_stream__timeout, git_socket_stream__connect_timeout;
extern int klado_ssh_socket(native_socket *out, const char *host, const char *port, int timeout);

/* 只复制原生操作表，不缓存任何地址、连接或代理配置。流注册表由 libgit2 加锁，
 * 在首次注册前取出默认实现，之后直连能沿用原生 DNS、超时、keepalive 和错误处理。 */
static git_stream original;

static int connect_stream(git_stream *base)
{
    socket_stream *stream = (socket_stream *)base;
    int rc = klado_ssh_socket(&stream->socket, stream->host, stream->port, base->connect_timeout);
    return rc == GIT_PASSTHROUGH ? original.connect(base) : rc;
}

static void free_stream(git_stream *base)
{
    /* host 和 port 与流一次分配。套接字仍由原生 close 释放。 */
    free(base);
}

static int create_stream(git_stream **out, const char *host, const char *port)
{
    size_t host_size = strlen(host) + 1, port_size = port ? strlen(port) + 1 : 0;
    socket_stream *stream;
    if (host_size > SIZE_MAX - sizeof(*stream) || port_size > SIZE_MAX - sizeof(*stream) - host_size)
        return GIT_EINVALIDSPEC;
    stream = malloc(sizeof(*stream) + host_size + port_size);
    if (!stream) {
        git_error_set_oom();
        return -1;
    }
    stream->base = original;
    stream->base.connect = connect_stream;
    stream->base.free = free_stream;
    stream->base.timeout = git_socket_stream__timeout;
    stream->base.connect_timeout = git_socket_stream__connect_timeout;
    stream->host = (char *)(stream + 1);
    stream->port = port ? stream->host + host_size : NULL;
    memcpy(stream->host, host, host_size);
    if (port) memcpy(stream->port, port, port_size);
    stream->socket = (native_socket)-1;
    *out = &stream->base;
    return 0;
}

int klado_register_socket(void)
{
    git_stream_registration previous = { 0 };
    git_stream_registration registration = { GIT_STREAM_VERSION, create_stream, NULL };
    git_stream *prototype;
    if (git_stream_registry_lookup(&previous, GIT_STREAM_STANDARD) != GIT_ENOTFOUND)
        return -1;
    /* 构造函数只初始化操作表，不解析或连接此地址。 */
    if (git_socket_stream_new(&prototype, "127.0.0.1", "22") < 0)
        return -1;
    original = *prototype;
    prototype->free(prototype);
    return git_stream_register(GIT_STREAM_STANDARD, &registration);
}
