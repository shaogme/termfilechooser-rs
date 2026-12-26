#include <gio/gio.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const gchar *portal_name = "org.freedesktop.portal.Desktop";
static const gchar *backend_name = "org.freedesktop.impl.portal.desktop.termfilechooser_rs";
static const gchar *portal_path = "/org/freedesktop/portal/desktop";
static const gchar *file_chooser_interface = "org.freedesktop.portal.FileChooser";
static const gchar *request_interface = "org.freedesktop.portal.Request";

typedef struct {
    GMainLoop *loop;
    gchar *request_path;
    gchar *response_path;
    guint response_code;
    GVariant *results;
    gboolean received;
    gboolean timed_out;
} ResponseState;

typedef struct {
    const gchar *name;
    const gchar *method;
    const gchar *title;
    const gchar *current_folder;
    const gchar *current_name;
    gboolean multiple;
    gboolean directory;
    gboolean writable;
    guint expected_response;
    const gchar *const *expected_paths;
    gsize expected_path_count;
} PortalScenario;

static void response_received(
    GDBusConnection *connection,
    const gchar *sender_name,
    const gchar *object_path,
    const gchar *interface_name,
    const gchar *signal_name,
    GVariant *parameters,
    gpointer user_data
) {
    (void)connection;
    (void)sender_name;
    (void)interface_name;
    (void)signal_name;
    ResponseState *state = user_data;
    if (state->received || (state->request_path != NULL && g_strcmp0(state->request_path, object_path) != 0)) {
        return;
    }
    g_variant_get(parameters, "(u@a{sv})", &state->response_code, &state->results);
    state->response_path = g_strdup(object_path);
    state->received = TRUE;
    if (state->request_path != NULL) {
        g_main_loop_quit(state->loop);
    }
}

static gboolean response_timeout(gpointer user_data) {
    ResponseState *state = user_data;
    state->timed_out = TRUE;
    g_main_loop_quit(state->loop);
    return G_SOURCE_REMOVE;
}

static GVariant *request_options(const PortalScenario *scenario) {
    GVariantBuilder options;
    g_variant_builder_init(&options, G_VARIANT_TYPE("a{sv}"));
    if (scenario->current_folder != NULL) {
        gsize length = strlen(scenario->current_folder) + 1;
        GVariant *path_bytes = g_variant_new_fixed_array(
            G_VARIANT_TYPE_BYTE,
            scenario->current_folder,
            length,
            sizeof(guchar)
        );
        g_variant_builder_add(&options, "{sv}", "current_folder", path_bytes);
    }
    if (scenario->current_name != NULL) {
        g_variant_builder_add(&options, "{sv}", "current_name", g_variant_new_string(scenario->current_name));
    }
    if (scenario->multiple) {
        g_variant_builder_add(&options, "{sv}", "multiple", g_variant_new_boolean(TRUE));
    }
    if (scenario->directory) {
        g_variant_builder_add(&options, "{sv}", "directory", g_variant_new_boolean(TRUE));
    }
    if (scenario->writable) {
        g_variant_builder_add(&options, "{sv}", "writable", g_variant_new_boolean(TRUE));
    }
    return g_variant_builder_end(&options);
}

static gboolean response_matches(const PortalScenario *scenario, ResponseState *state) {
    if (!state->received || state->response_code != scenario->expected_response) {
        return FALSE;
    }

    GVariant *uris = g_variant_lookup_value(state->results, "uris", G_VARIANT_TYPE("as"));
    if (scenario->expected_response != 0) {
        gboolean empty = uris == NULL || g_variant_n_children(uris) == 0;
        g_clear_pointer(&uris, g_variant_unref);
        return empty;
    }
    if (uris == NULL || g_variant_n_children(uris) != scenario->expected_path_count) {
        g_clear_pointer(&uris, g_variant_unref);
        return FALSE;
    }

    gboolean matches = TRUE;
    for (gsize index = 0; index < scenario->expected_path_count; index++) {
        GError *error = NULL;
        gchar *expected_uri = g_filename_to_uri(scenario->expected_paths[index], NULL, &error);
        if (expected_uri == NULL) {
            g_printerr("cannot encode expected path for scenario=%s: %s\n", scenario->name, error->message);
            g_clear_error(&error);
            matches = FALSE;
            break;
        }
        GVariant *uri_value = g_variant_get_child_value(uris, index);
        const gchar *actual_uri = g_variant_get_string(uri_value, NULL);
        if (g_strcmp0(actual_uri, expected_uri) != 0) {
            matches = FALSE;
        }
        g_variant_unref(uri_value);
        g_free(expected_uri);
        if (!matches) {
            break;
        }
    }
    g_variant_unref(uris);

    GVariant *writable = g_variant_lookup_value(state->results, "writable", NULL);
    if (g_strcmp0(scenario->method, "OpenFile") == 0) {
        if ((scenario->writable && writable == NULL)
            || (writable != NULL
                && (!g_variant_is_of_type(writable, G_VARIANT_TYPE_BOOLEAN)
                    || g_variant_get_boolean(writable) != scenario->writable))) {
            matches = FALSE;
        }
    } else if (writable != NULL) {
        matches = FALSE;
    }
    g_clear_pointer(&writable, g_variant_unref);
    return matches;
}

static gsize response_uri_count(ResponseState *state) {
    GVariant *uris = g_variant_lookup_value(state->results, "uris", G_VARIANT_TYPE("as"));
    if (uris == NULL) {
        return 0;
    }
    gsize count = g_variant_n_children(uris);
    g_variant_unref(uris);
    return count;
}

static void print_response(const PortalScenario *scenario, ResponseState *state) {
    g_print(
        "scenario=%s method=%s response=%u expected_response=%u uri_count=%" G_GSIZE_FORMAT "%s\n",
        scenario->name,
        scenario->method,
        state->received ? state->response_code : G_MAXUINT,
        scenario->expected_response,
        state->received ? response_uri_count(state) : 0,
        state->timed_out ? " timeout=true" : ""
    );
    if (!state->received) {
        return;
    }
    GVariant *uris = g_variant_lookup_value(state->results, "uris", G_VARIANT_TYPE("as"));
    if (uris == NULL) {
        return;
    }
    for (gsize index = 0; index < g_variant_n_children(uris); index++) {
        GVariant *uri_value = g_variant_get_child_value(uris, index);
        g_print("scenario=%s uri[%" G_GSIZE_FORMAT "]=%s\n", scenario->name, index, g_variant_get_string(uri_value, NULL));
        g_variant_unref(uri_value);
    }
    g_variant_unref(uris);
    GVariant *writable = g_variant_lookup_value(state->results, "writable", NULL);
    if (writable != NULL) {
        if (g_variant_is_of_type(writable, G_VARIANT_TYPE_BOOLEAN)) {
            g_print(
                "scenario=%s writable=%s\n",
                scenario->name,
                g_variant_get_boolean(writable) ? "true" : "false"
            );
        }
        g_variant_unref(writable);
    }
}

static gboolean portal_request(GDBusConnection *connection, const PortalScenario *scenario) {
    ResponseState state = { 0 };
    state.loop = g_main_loop_new(NULL, FALSE);
    guint subscription = g_dbus_connection_signal_subscribe(
        connection,
        portal_name,
        request_interface,
        "Response",
        NULL,
        NULL,
        G_DBUS_SIGNAL_FLAGS_NONE,
        response_received,
        &state,
        NULL
    );

    GError *error = NULL;
    GVariant *reply = g_dbus_connection_call_sync(
        connection,
        portal_name,
        portal_path,
        file_chooser_interface,
        scenario->method,
        g_variant_new("(ss@a{sv})", "", scenario->title, request_options(scenario)),
        G_VARIANT_TYPE("(o)"),
        G_DBUS_CALL_FLAGS_NONE,
        30000,
        NULL,
        &error
    );
    if (reply == NULL) {
        g_printerr("scenario=%s method=%s call failed: %s\n", scenario->name, scenario->method, error->message);
        g_clear_error(&error);
        g_dbus_connection_signal_unsubscribe(connection, subscription);
        g_main_loop_unref(state.loop);
        return FALSE;
    }

    g_variant_get(reply, "(o)", &state.request_path);
    g_variant_unref(reply);
    if (state.received && g_strcmp0(state.request_path, state.response_path) != 0) {
        g_clear_pointer(&state.results, g_variant_unref);
        g_clear_pointer(&state.response_path, g_free);
        state.received = FALSE;
    }
    if (!state.received) {
        guint timeout = g_timeout_add_seconds(30, response_timeout, &state);
        g_main_loop_run(state.loop);
        if (!state.timed_out) {
            g_source_remove(timeout);
        }
    }

    gboolean valid = response_matches(scenario, &state);
    print_response(scenario, &state);
    if (!valid) {
        g_printerr("scenario=%s portal response or URI assertion failed\n", scenario->name);
    }
    g_dbus_connection_signal_unsubscribe(connection, subscription);
    g_clear_pointer(&state.results, g_variant_unref);
    g_clear_pointer(&state.response_path, g_free);
    g_clear_pointer(&state.request_path, g_free);
    g_main_loop_unref(state.loop);
    return valid;
}

static gchar *fixture_path(const gchar *root, const gchar *relative) {
    return g_build_filename(root, relative, NULL);
}

static gboolean backend_writable_request(
    GDBusConnection *connection,
    const PortalScenario *scenario
) {
    GError *error = NULL;
    GVariant *reply = g_dbus_connection_call_sync(
        connection,
        backend_name,
        portal_path,
        "org.freedesktop.impl.portal.FileChooser",
        "OpenFile",
        g_variant_new(
            "(osss@a{sv})",
            "/org/freedesktop/portal/desktop/request/manager_vm/writable",
            "manager-vm",
            "",
            scenario->title,
            request_options(scenario)
        ),
        G_VARIANT_TYPE("(ua{sv})"),
        G_DBUS_CALL_FLAGS_NONE,
        30000,
        NULL,
        &error
    );
    if (reply == NULL) {
        g_printerr("scenario=%s backend request failed: %s\n", scenario->name, error->message);
        g_clear_error(&error);
        return FALSE;
    }

    ResponseState state = { .received = TRUE };
    g_variant_get(reply, "(u@a{sv})", &state.response_code, &state.results);
    gboolean valid = response_matches(scenario, &state);
    print_response(scenario, &state);
    if (!valid) {
        g_printerr("scenario=%s backend response or URI assertion failed\n", scenario->name);
    }
    g_variant_unref(state.results);
    g_variant_unref(reply);
    return valid;
}

static gboolean run_named_scenario(GDBusConnection *connection, const gchar *name) {
    const gchar *root = g_getenv("TFC_VM_FIXTURE_ROOT");
    if (root == NULL) {
        g_printerr("TFC_VM_FIXTURE_ROOT is required for manager scenarios\n");
        return FALSE;
    }

    gchar *single_yazi = fixture_path(root, "yazi-single/chosen file # $.txt");
    gchar *single_ranger = fixture_path(root, "ranger-single/chosen file # $.txt");
    gchar *multiple_first = fixture_path(root, "multiple/first file # $.txt");
    gchar *multiple_second = fixture_path(root, "multiple/second file # $.txt");
    gchar *open_directory = fixture_path(root, "open-directory/selected directory # $");
    gchar *multiple_directory_first = fixture_path(root, "open-multiple-directories/first directory # $");
    gchar *multiple_directory_second = fixture_path(root, "open-multiple-directories/second directory # $");
    gchar *save_target = fixture_path(root, "save-start/save directory # $/save target # $.txt");
    const gchar *paths[2] = { NULL, NULL };
    PortalScenario scenario = {
        .name = name,
        .method = "OpenFile",
        .title = "Manager VM acceptance",
        .expected_response = 0,
    };

    if (g_strcmp0(name, "yazi-single") == 0) {
        scenario.current_folder = fixture_path(root, "yazi-single");
        paths[0] = single_yazi;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 1;
    } else if (g_strcmp0(name, "writable-open") == 0) {
        scenario.current_folder = fixture_path(root, "yazi-single");
        scenario.writable = TRUE;
        paths[0] = single_yazi;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 1;
    } else if (g_strcmp0(name, "ranger-single") == 0) {
        scenario.current_folder = fixture_path(root, "ranger-single");
        paths[0] = single_ranger;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 1;
    } else if (g_strcmp0(name, "open-multiple-files") == 0 || g_strcmp0(name, "yazi-multiple") == 0) {
        scenario.current_folder = fixture_path(root, "multiple");
        scenario.multiple = TRUE;
        paths[0] = g_strcmp0(name, "yazi-multiple") == 0 ? multiple_second : multiple_first;
        paths[1] = g_strcmp0(name, "yazi-multiple") == 0 ? multiple_first : multiple_second;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 2;
    } else if (g_strcmp0(name, "open-multiple-directories") == 0) {
        scenario.current_folder = fixture_path(root, "open-multiple-directories");
        scenario.multiple = TRUE;
        scenario.directory = TRUE;
        paths[0] = multiple_directory_first;
        paths[1] = multiple_directory_second;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 2;
    } else if (g_strcmp0(name, "open-directory") == 0) {
        scenario.current_folder = fixture_path(root, "open-directory");
        scenario.directory = TRUE;
        paths[0] = open_directory;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 1;
    } else if (g_strcmp0(name, "save-file") == 0) {
        scenario.method = "SaveFile";
        scenario.current_folder = fixture_path(root, "save-start");
        scenario.current_name = "save target # $.txt";
        paths[0] = save_target;
        scenario.expected_paths = paths;
        scenario.expected_path_count = 1;
    } else if (g_strcmp0(name, "cancel-menu") == 0 || g_strcmp0(name, "cancel-manager") == 0) {
        scenario.current_folder = g_strcmp0(name, "cancel-manager") == 0
            ? fixture_path(root, "ranger-single")
            : fixture_path(root, "yazi-single");
        scenario.expected_response = 1;
    } else {
        g_printerr("unknown manager VM scenario: %s\n", name);
        g_free(single_yazi);
        g_free(single_ranger);
        g_free(multiple_first);
        g_free(multiple_second);
        g_free(open_directory);
        g_free(multiple_directory_first);
        g_free(multiple_directory_second);
        g_free(save_target);
        return FALSE;
    }

    gboolean success = g_strcmp0(name, "writable-open") == 0
        ? backend_writable_request(connection, &scenario)
        : portal_request(connection, &scenario);
    g_free((gchar *)scenario.current_folder);
    g_free(single_yazi);
    g_free(single_ranger);
    g_free(multiple_first);
    g_free(multiple_second);
    g_free(open_directory);
    g_free(multiple_directory_first);
    g_free(multiple_directory_second);
    g_free(save_target);
    return success;
}

static gboolean run_legacy_smoke(GDBusConnection *connection) {
    const gchar *selected_file = g_getenv("TFC_VM_SELECTED_FILE");
    const gchar *save_target = g_getenv("TFC_VM_SAVE_TARGET");
    const gchar *first_directory = g_getenv("TFC_VM_FIRST_DIRECTORY");
    const gchar *second_directory = g_getenv("TFC_VM_SECOND_DIRECTORY");
    if (selected_file == NULL || save_target == NULL
        || first_directory == NULL || second_directory == NULL) {
        g_printerr("selected file, save target, and both directory fixtures are required\n");
        return FALSE;
    }
    gchar *save_name = g_path_get_basename(save_target);
    gchar *save_directory = g_path_get_dirname(save_target);
    const gchar *open_paths[] = { selected_file };
    const gchar *save_paths[] = { save_target };
    const gchar *directory_paths[] = { first_directory, second_directory };
    PortalScenario open = {
        .name = "legacy-open-file",
        .method = "OpenFile",
        .title = "Open acceptance fixture",
        .expected_paths = open_paths,
        .expected_path_count = 1,
        .expected_response = 0,
    };
    PortalScenario save = {
        .name = "legacy-save-file",
        .method = "SaveFile",
        .title = "Save acceptance fixture",
        .current_folder = save_directory,
        .current_name = save_name,
        .expected_paths = save_paths,
        .expected_path_count = 1,
        .expected_response = 0,
    };
    PortalScenario multiple_directories = {
        .name = "open-multiple-directories",
        .method = "OpenFile",
        .title = "Open directories acceptance fixture",
        .current_folder = first_directory,
        .multiple = TRUE,
        .directory = TRUE,
        .expected_paths = directory_paths,
        .expected_path_count = 2,
        .expected_response = 0,
    };
    gboolean open_ok = portal_request(connection, &open);
    gboolean save_ok = open_ok && portal_request(connection, &save);
    gboolean directories_ok = save_ok && portal_request(connection, &multiple_directories);
    g_free(save_directory);
    g_free(save_name);
    return open_ok && save_ok && directories_ok;
}

int main(int argc, char **argv) {
    if (argc > 2) {
        g_printerr("usage: portal-client-probe [SCENARIO]\n");
        return EXIT_FAILURE;
    }
    GError *error = NULL;
    GDBusConnection *connection = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &error);
    if (connection == NULL) {
        g_printerr("cannot connect to the session bus: %s\n", error->message);
        g_clear_error(&error);
        return EXIT_FAILURE;
    }

    gboolean success = argc == 1
        ? run_legacy_smoke(connection)
        : run_named_scenario(connection, argv[1]);
    g_object_unref(connection);
    return success ? EXIT_SUCCESS : EXIT_FAILURE;
}
