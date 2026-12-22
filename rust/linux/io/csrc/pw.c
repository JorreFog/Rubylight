// A small PipeWire client for Rubylight: one connection with a mirror of the nodes and the
// default devices, capture and playback streams, and virtual sinks. Everything runs on one
// pw_thread_loop; the callbacks reach Rust from PipeWire's data thread (stream data) or the loop
// thread (changes).
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <spa/utils/hook.h>

#include <pipewire/extensions/metadata.h>
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/props.h>
#include <spa/utils/result.h>

#define MAX_CHANNELS 16

typedef void (*rl_changed)(void *user);
typedef void (*rl_data)(void *user, float *samples, uint32_t frames, uint32_t channels);
typedef void (*rl_state)(void *user, int state, const char *error);

struct node {
	struct spa_list link;
	uint32_t id;
	uint64_t serial;
	int32_t pid;
	uint32_t channels;
	char *name, *description, *class, *position, *binary, *app, *driver;
	struct pw_node *proxy;
	struct spa_hook listener;
	struct rl_pw *pw;
	bool running;
};
struct client {
	struct spa_list link;
	uint32_t id;
	int32_t pid;
	char *binary;
	struct pw_client *proxy;
	struct spa_hook listener;
	struct rl_pw *pw;
};

struct rl_pw {
	struct pw_thread_loop *loop;
	struct pw_context *context;
	struct pw_core *core;
	struct pw_registry *registry;
	struct pw_metadata *metadata;
	uint32_t metadata_id;
	struct spa_hook core_listener, registry_listener, metadata_listener;
	struct spa_list nodes, clients;
	// Current and user-configured default sink and source names.
	char *defaults[4];
	int pending, done;
	bool broken;
	rl_changed changed;
	void *user;
};

struct rl_stream {
	struct rl_pw *pw;
	struct pw_stream *stream;
	struct spa_hook listener;
	rl_data data;
	rl_state state;
	void *user;
	uint32_t channels, rate;
	bool playback;
};

static char *copy(const char *text) { return text ? strdup(text) : NULL; }
static void replace(char **slot, const char *text)
{
	if (text) {
		free(*slot);
		*slot = strdup(text);
	}
}
static void tell(struct rl_pw *pw)
{
	if (pw->changed)
		pw->changed(pw->user);
}

static struct client *client_by_id(struct rl_pw *pw, uint32_t id)
{
	struct client *client;
	spa_list_for_each(client, &pw->clients, link)
		if (client->id == id)
			return client;
	return NULL;
}

static void read_node(struct node *node, const struct spa_dict *props)
{
	const char *text;
	if (!props)
		return;
	replace(&node->name, spa_dict_lookup(props, PW_KEY_NODE_NAME));
	replace(&node->description, spa_dict_lookup(props, PW_KEY_NODE_DESCRIPTION));
	replace(&node->class, spa_dict_lookup(props, PW_KEY_MEDIA_CLASS));
	replace(&node->position, spa_dict_lookup(props, "audio.position"));
	replace(&node->binary, spa_dict_lookup(props, PW_KEY_APP_PROCESS_BINARY));
	replace(&node->app, spa_dict_lookup(props, PW_KEY_APP_NAME));
	replace(&node->driver, spa_dict_lookup(props, "device.api"));
	if ((text = spa_dict_lookup(props, PW_KEY_OBJECT_SERIAL)))
		node->serial = strtoull(text, NULL, 10);
	if ((text = spa_dict_lookup(props, PW_KEY_AUDIO_CHANNELS)))
		node->channels = atoi(text);
	if ((text = spa_dict_lookup(props, PW_KEY_APP_PROCESS_ID)))
		node->pid = atoi(text);
	if (node->pid <= 0 && (text = spa_dict_lookup(props, PW_KEY_CLIENT_ID))) {
		struct client *client = client_by_id(node->pw, atoi(text));
		if (client) {
			node->pid = client->pid;
			if (!node->binary)
				node->binary = copy(client->binary);
		}
	}
}
static void node_info(void *data, const struct pw_node_info *info)
{
	struct node *node = data;
	bool running = info->state == PW_NODE_STATE_RUNNING;
	if (info->change_mask & PW_NODE_CHANGE_MASK_PROPS)
		read_node(node, info->props);
	node->running = running;
	tell(node->pw);
}
static const struct pw_node_events node_events = {
	PW_VERSION_NODE_EVENTS,
	.info = node_info,
};
static void client_info(void *data, const struct pw_client_info *info)
{
	struct client *client = data;
	const char *text;
	if (!info->props)
		return;
	if ((text = spa_dict_lookup(info->props, PW_KEY_APP_PROCESS_ID)) ||
	    (text = spa_dict_lookup(info->props, PW_KEY_SEC_PID)))
		client->pid = atoi(text);
	replace(&client->binary, spa_dict_lookup(info->props, PW_KEY_APP_PROCESS_BINARY));
}
static const struct pw_client_events client_events = {
	PW_VERSION_CLIENT_EVENTS,
	.info = client_info,
};

static char *json_name(const char *value)
{
	// {"name":"..."}; node names hold no escapes.
	const char *start = value ? strstr(value, "\"name\"") : NULL, *end;
	if (!start || !(start = strchr(start + 6, ':')) || !(start = strchr(start, '"')))
		return NULL;
	if (!(end = strchr(++start, '"')))
		return NULL;
	return strndup(start, end - start);
}
static int metadata_property(void *data, uint32_t subject, const char *key, const char *type,
			     const char *value)
{
	static const char *const keys[4] = {
		"default.audio.sink", "default.audio.source",
		"default.configured.audio.sink", "default.configured.audio.source",
	};
	struct rl_pw *pw = data;
	(void)type;
	if (subject != PW_ID_CORE)
		return 0;
	for (int i = 0; i < 4; i++) {
		if (!key || !strcmp(key, keys[i])) {
			free(pw->defaults[i]);
			pw->defaults[i] = key ? json_name(value) : NULL;
		}
	}
	tell(pw);
	return 0;
}
static const struct pw_metadata_events metadata_events = {
	PW_VERSION_METADATA_EVENTS,
	.property = metadata_property,
};

static void global(void *data, uint32_t id, uint32_t permissions, const char *type,
		   uint32_t version, const struct spa_dict *props)
{
	struct rl_pw *pw = data;
	(void)permissions;
	(void)version;
	if (!strcmp(type, PW_TYPE_INTERFACE_Node)) {
		struct node *node = calloc(1, sizeof(*node));
		node->id = id;
		node->pw = pw;
		read_node(node, props);
		node->proxy = pw_registry_bind(pw->registry, id, type, PW_VERSION_NODE, 0);
		if (node->proxy)
			pw_node_add_listener(node->proxy, &node->listener, &node_events, node);
		spa_list_append(&pw->nodes, &node->link);
	} else if (!strcmp(type, PW_TYPE_INTERFACE_Client)) {
		struct client *client = calloc(1, sizeof(*client));
		client->id = id;
		client->pw = pw;
		client->proxy = pw_registry_bind(pw->registry, id, type, PW_VERSION_CLIENT, 0);
		if (client->proxy)
			pw_client_add_listener(client->proxy, &client->listener, &client_events, client);
		spa_list_append(&pw->clients, &client->link);
	} else if (!strcmp(type, PW_TYPE_INTERFACE_Metadata) && !pw->metadata && props) {
		const char *name = spa_dict_lookup(props, PW_KEY_METADATA_NAME);
		if (name && !strcmp(name, "default")) {
			pw->metadata = pw_registry_bind(pw->registry, id, type, PW_VERSION_METADATA, 0);
			pw->metadata_id = id;
			if (pw->metadata)
				pw_metadata_add_listener(pw->metadata, &pw->metadata_listener,
							 &metadata_events, pw);
		}
	}
}
static void free_node(struct node *node)
{
	spa_list_remove(&node->link);
	if (node->proxy) {
		spa_hook_remove(&node->listener);
		pw_proxy_destroy((struct pw_proxy *)node->proxy);
	}
	free(node->name);
	free(node->description);
	free(node->class);
	free(node->position);
	free(node->binary);
	free(node->app);
	free(node->driver);
	free(node);
}
static void free_client(struct client *client)
{
	spa_list_remove(&client->link);
	if (client->proxy) {
		spa_hook_remove(&client->listener);
		pw_proxy_destroy((struct pw_proxy *)client->proxy);
	}
	free(client->binary);
	free(client);
}
static void drop_metadata(struct rl_pw *pw)
{
	if (pw->metadata) {
		spa_hook_remove(&pw->metadata_listener);
		pw_proxy_destroy((struct pw_proxy *)pw->metadata);
		pw->metadata = NULL;
	}
}
static void global_remove(void *data, uint32_t id)
{
	struct rl_pw *pw = data;
	struct node *node;
	struct client *client;
	spa_list_for_each(node, &pw->nodes, link)
		if (node->id == id) {
			free_node(node);
			tell(pw);
			return;
		}
	if ((client = client_by_id(pw, id)))
		free_client(client);
	else if (pw->metadata && pw->metadata_id == id)
		drop_metadata(pw);
}
static const struct pw_registry_events registry_events = {
	PW_VERSION_REGISTRY_EVENTS,
	.global = global,
	.global_remove = global_remove,
};
static void core_done(void *data, uint32_t id, int seq)
{
	struct rl_pw *pw = data;
	if (id == PW_ID_CORE) {
		pw->done = seq;
		pw_thread_loop_signal(pw->loop, false);
	}
}
static void core_error(void *data, uint32_t id, int seq, int res, const char *message)
{
	struct rl_pw *pw = data;
	(void)seq;
	(void)message;
	if (id == PW_ID_CORE && res == -EPIPE) {
		pw->broken = true;
		tell(pw);
		pw_thread_loop_signal(pw->loop, false);
	}
}
static const struct pw_core_events core_events = {
	PW_VERSION_CORE_EVENTS,
	.done = core_done,
	.error = core_error,
};

// Waits, with the loop locked, until the server handled everything sent so far.
static int round_trip(struct rl_pw *pw)
{
	int seq = pw_core_sync(pw->core, PW_ID_CORE, 0);
	while (pw->done != seq && !pw->broken)
		if (pw_thread_loop_timed_wait(pw->loop, 2) != 0)
			return -ETIMEDOUT;
	return pw->broken ? -EPIPE : 0;
}

void rl_pw_close(struct rl_pw *pw);
struct rl_pw *rl_pw_open(rl_changed changed, void *user, int *error)
{
	static pthread_once_t once = PTHREAD_ONCE_INIT;
	extern void rl_pw_init_once(void);
	pthread_once(&once, rl_pw_init_once);
	struct rl_pw *pw = calloc(1, sizeof(*pw));
	spa_list_init(&pw->nodes);
	spa_list_init(&pw->clients);
	pw->done = -1;
	pw->loop = pw_thread_loop_new("rubylight-audio", NULL);
	pw->context = pw_context_new(pw_thread_loop_get_loop(pw->loop), NULL, 0);
	if (!pw->context || pw_thread_loop_start(pw->loop) < 0) {
		*error = -errno;
		rl_pw_close(pw);
		return NULL;
	}
	pw_thread_loop_lock(pw->loop);
	pw->core = pw_context_connect(
		pw->context,
		pw_properties_new(PW_KEY_APP_NAME, "Rubylight", PW_KEY_APP_ICON_NAME, "rubylight", NULL),
		0);
	if (!pw->core) {
		*error = -errno;
		pw_thread_loop_unlock(pw->loop);
		rl_pw_close(pw);
		return NULL;
	}
	pw_core_add_listener(pw->core, &pw->core_listener, &core_events, pw);
	pw->registry = pw_core_get_registry(pw->core, PW_VERSION_REGISTRY, 0);
	pw_registry_add_listener(pw->registry, &pw->registry_listener, &registry_events, pw);
	// The first trip brings the objects, the second what was bound for them.
	*error = round_trip(pw);
	if (!*error)
		*error = round_trip(pw);
	pw->changed = changed;
	pw->user = user;
	pw_thread_loop_unlock(pw->loop);
	if (*error) {
		rl_pw_close(pw);
		return NULL;
	}
	return pw;
}
void rl_pw_init_once(void) { pw_init(NULL, NULL); }

void rl_pw_close(struct rl_pw *pw)
{
	struct node *node, *next_node;
	struct client *client, *next_client;
	if (pw->loop)
		pw_thread_loop_stop(pw->loop);
	spa_list_for_each_safe(node, next_node, &pw->nodes, link) free_node(node);
	spa_list_for_each_safe(client, next_client, &pw->clients, link) free_client(client);
	drop_metadata(pw);
	if (pw->registry)
		pw_proxy_destroy((struct pw_proxy *)pw->registry);
	if (pw->core)
		pw_core_disconnect(pw->core);
	if (pw->context)
		pw_context_destroy(pw->context);
	if (pw->loop)
		pw_thread_loop_destroy(pw->loop);
	for (int i = 0; i < 4; i++)
		free(pw->defaults[i]);
	free(pw);
}
int rl_pw_broken(struct rl_pw *pw) { return pw->broken; }

struct rl_node {
	uint32_t id;
	uint64_t serial;
	int32_t pid;
	uint32_t channels;
	int32_t running;
	const char *name, *description, *class, *position, *binary, *app, *driver;
};
void rl_pw_nodes(struct rl_pw *pw, void (*each)(void *user, const struct rl_node *node), void *user)
{
	struct node *node;
	pw_thread_loop_lock(pw->loop);
	spa_list_for_each(node, &pw->nodes, link) {
		struct rl_node out = {
			.id = node->id,
			.serial = node->serial,
			.pid = node->pid,
			.channels = node->channels,
			.running = node->running,
			.name = node->name,
			.description = node->description,
			.class = node->class,
			.position = node->position,
			.binary = node->binary,
			.app = node->app,
			.driver = node->driver,
		};
		each(user, &out);
	}
	pw_thread_loop_unlock(pw->loop);
}
// which: 0 sink, 1 source, 2 configured sink, 3 configured source. The caller frees the text.
char *rl_pw_default(struct rl_pw *pw, int which)
{
	pw_thread_loop_lock(pw->loop);
	char *name = copy(pw->defaults[which]);
	pw_thread_loop_unlock(pw->loop);
	return name;
}
int rl_pw_set_metadata(struct rl_pw *pw, uint32_t subject, const char *key, const char *type,
		       const char *value)
{
	int result = -ENOENT;
	pw_thread_loop_lock(pw->loop);
	if (pw->metadata) {
		pw_metadata_set_property(pw->metadata, subject, key, type, value);
		result = round_trip(pw);
	}
	pw_thread_loop_unlock(pw->loop);
	return result;
}
int rl_pw_sync(struct rl_pw *pw)
{
	pw_thread_loop_lock(pw->loop);
	int result = round_trip(pw);
	pw_thread_loop_unlock(pw->loop);
	return result;
}

struct sink_error {
	struct rl_pw *pw;
	int result;
};
static void sink_failed(void *data, int seq, int res, const char *message)
{
	struct sink_error *error = data;
	(void)seq;
	(void)message;
	error->result = res;
}
static const struct pw_proxy_events sink_events = {
	PW_VERSION_PROXY_EVENTS,
	.error = sink_failed,
};
// A null sink that lives as long as the returned proxy or this connection. While it plays, its
// graph runs `quantum` frames per cycle, whatever the programs on it ask for.
struct pw_proxy *rl_pw_create_sink(struct rl_pw *pw, const char *name, const char *description,
				   uint32_t channels, const char *position, uint32_t rate,
				   uint32_t quantum, int *error)
{
	char channel_text[16], rate_text[16], quantum_text[16];
	struct sink_error failed = { .pw = pw };
	struct spa_hook listener;
	snprintf(channel_text, sizeof(channel_text), "%u", channels);
	snprintf(rate_text, sizeof(rate_text), "%u", rate);
	snprintf(quantum_text, sizeof(quantum_text), "%u", quantum);
	pw_thread_loop_lock(pw->loop);
	struct pw_properties *props = pw_properties_new(
		PW_KEY_FACTORY_NAME, "support.null-audio-sink",
		PW_KEY_NODE_NAME, name,
		PW_KEY_NODE_DESCRIPTION, description,
		PW_KEY_MEDIA_CLASS, "Audio/Sink",
		PW_KEY_NODE_VIRTUAL, "true",
		PW_KEY_AUDIO_CHANNELS, channel_text,
		"audio.position", position,
		PW_KEY_AUDIO_RATE, rate_text,
		"node.force-quantum", quantum_text,
		"monitor.channel-volumes", "true",
		"priority.session", "0",
		"priority.driver", "2000",
		NULL);
	struct pw_proxy *proxy = pw_core_create_object(pw->core, "adapter", PW_TYPE_INTERFACE_Node,
						       PW_VERSION_NODE, &props->dict, 0);
	pw_properties_free(props);
	if (!proxy) {
		*error = -errno;
	} else {
		spa_zero(listener);
		pw_proxy_add_listener(proxy, &listener, &sink_events, &failed);
		*error = round_trip(pw);
		if (!*error)
			*error = round_trip(pw);
		if (!*error)
			*error = failed.result;
		spa_hook_remove(&listener);
		if (*error) {
			pw_proxy_destroy(proxy);
			proxy = NULL;
		}
	}
	pw_thread_loop_unlock(pw->loop);
	return proxy;
}
void rl_pw_destroy_proxy(struct rl_pw *pw, struct pw_proxy *proxy)
{
	pw_thread_loop_lock(pw->loop);
	pw_proxy_destroy(proxy);
	round_trip(pw);
	pw_thread_loop_unlock(pw->loop);
}

static void stream_process(void *data)
{
	struct rl_stream *stream = data;
	struct pw_buffer *buffer = pw_stream_dequeue_buffer(stream->stream);
	if (!buffer)
		return;
	struct spa_data *plane = &buffer->buffer->datas[0];
	uint32_t stride = stream->channels * sizeof(float);
	if (plane->data) {
		if (stream->playback) {
			uint32_t frames = plane->maxsize / stride;
#if PW_CHECK_VERSION(0, 3, 49)
			if (buffer->requested)
				frames = SPA_MIN(frames, buffer->requested);
#endif
			stream->data(stream->user, plane->data, frames, stream->channels);
			plane->chunk->offset = 0;
			plane->chunk->stride = stride;
			plane->chunk->size = frames * stride;
		} else {
			uint32_t offset = SPA_MIN(plane->chunk->offset, plane->maxsize);
			uint32_t size = SPA_MIN(plane->chunk->size, plane->maxsize - offset);
			if (size >= stride)
				stream->data(stream->user, SPA_PTROFF(plane->data, offset, float),
					     size / stride, stream->channels);
		}
	}
	pw_stream_queue_buffer(stream->stream, buffer);
}
static void stream_changed(void *data, enum pw_stream_state old, enum pw_stream_state state,
			   const char *error)
{
	struct rl_stream *stream = data;
	(void)old;
	stream->state(stream->user, state, error);
	pw_thread_loop_signal(stream->pw->loop, false);
}
static const struct pw_stream_events stream_events = {
	PW_VERSION_STREAM_EVENTS,
	.state_changed = stream_changed,
	.process = stream_process,
};

// Opens a stream of interleaved 32-bit float samples.
//   kind 0: capture what plays on the sink `target` (or the default sink when null)
//   kind 1: play to the sink `target`
//   kind 2: a virtual microphone other programs record from; `target` is its node name
//   kind 3: capture what one program's output stream plays; `target` is its serial
struct rl_stream *rl_pw_stream(struct rl_pw *pw, int kind, const char *target, const char *name,
			       uint32_t rate, uint32_t channels, const uint32_t *positions,
			       uint32_t latency_frames, rl_data data, rl_state state, void *user,
			       int *error)
{
	uint8_t pod[1024];
	struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(pod, sizeof(pod));
	const struct spa_pod *params[1];
	struct spa_audio_info_raw info = {
		.format = SPA_AUDIO_FORMAT_F32,
		.rate = rate,
		.channels = channels,
	};
	if (channels > MAX_CHANNELS) {
		*error = -EINVAL;
		return NULL;
	}
	for (uint32_t i = 0; i < channels; i++)
		info.position[i] = positions[i];
	params[0] = spa_format_audio_raw_build(&builder, SPA_PARAM_EnumFormat, &info);

	struct rl_stream *stream = calloc(1, sizeof(*stream));
	stream->pw = pw;
	stream->data = data;
	stream->state = state;
	stream->user = user;
	stream->channels = channels;
	stream->rate = rate;
	stream->playback = kind == 1 || kind == 2;
	struct pw_properties *props = pw_properties_new(
		PW_KEY_MEDIA_TYPE, "Audio",
		PW_KEY_MEDIA_CATEGORY, stream->playback ? "Playback" : "Capture",
		PW_KEY_MEDIA_ROLE, "Game",
		PW_KEY_NODE_NAME, name,
		PW_KEY_NODE_DESCRIPTION, name,
		"channelmix.upmix", "false",
		"node.dont-reconnect", kind == 1 || kind == 3 ? "true" : "false",
		NULL);
	pw_properties_setf(props, PW_KEY_NODE_LATENCY, "%u/%u", latency_frames, rate);
	if (kind == 0)
		pw_properties_set(props, PW_KEY_STREAM_CAPTURE_SINK, "true");
	if (kind == 2) {
		pw_properties_set(props, PW_KEY_NODE_NAME, target);
		pw_properties_set(props, PW_KEY_MEDIA_CLASS, "Audio/Source/Virtual");
		pw_properties_set(props, PW_KEY_NODE_VIRTUAL, "true");
	} else if (target) {
		pw_properties_set(props, PW_KEY_TARGET_OBJECT, target);
	}
	pw_thread_loop_lock(pw->loop);
	stream->stream = pw_stream_new(pw->core, name, props);
	if (!stream->stream) {
		*error = -errno;
		pw_thread_loop_unlock(pw->loop);
		free(stream);
		return NULL;
	}
	pw_stream_add_listener(stream->stream, &stream->listener, &stream_events, stream);
	enum pw_stream_flags flags = PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_RT_PROCESS;
	if (kind != 2)
		flags |= PW_STREAM_FLAG_AUTOCONNECT;
	*error = pw_stream_connect(stream->stream,
				   stream->playback ? PW_DIRECTION_OUTPUT : PW_DIRECTION_INPUT,
				   PW_ID_ANY, flags, params, 1);
	while (!*error) {
		const char *message = NULL;
		enum pw_stream_state now = pw_stream_get_state(stream->stream, &message);
		if (now == PW_STREAM_STATE_ERROR)
			*error = -ENODEV;
		// Paused is as far as a virtual microphone nobody records from gets.
		else if (now >= PW_STREAM_STATE_PAUSED)
			break;
		else if (pw_thread_loop_timed_wait(pw->loop, 2) != 0)
			*error = -ETIMEDOUT;
	}
	pw_thread_loop_unlock(pw->loop);
	if (*error) {
		extern void rl_pw_stream_close(struct rl_stream *);
		rl_pw_stream_close(stream);
		return NULL;
	}
	return stream;
}
void rl_pw_stream_close(struct rl_stream *stream)
{
	pw_thread_loop_lock(stream->pw->loop);
	spa_hook_remove(&stream->listener);
	pw_stream_destroy(stream->stream);
	pw_thread_loop_unlock(stream->pw->loop);
	free(stream);
}
uint32_t rl_pw_stream_node(struct rl_stream *stream)
{
	pw_thread_loop_lock(stream->pw->loop);
	uint32_t id = pw_stream_get_node_id(stream->stream);
	pw_thread_loop_unlock(stream->pw->loop);
	return id;
}
