package org.andruna.server;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;

/**
 * The addresses of the contacts provider (ADR 0231) and what each one
 * answers: the table it names, that table's columns and its MIME type. The
 * rows are {@link ContactsBook}'s, Windows' contacts; a table Windows has
 * nothing for (groups, the profile, the API before Android 2.0) is empty.
 * The columns are those of the ContactsContract (and legacy Contacts) column interfaces
 * the table's documentation names, so that an app's
 * {@code getColumnIndexOrThrow} finds what it looks for.
 *
 * <p>The patterns are those of Android's contacts provider: {@code #}
 * matches a number, {@code *} any one segment. An address no pattern
 * matches is not the provider's ({@link #match} returns null), and the
 * provider refuses it with IllegalArgumentException, as Android does.
 *
 * <p>Free of framework classes, for the host tests.
 */
final class ContactsTables {
    static final String AUTHORITY = "com.android.contacts";
    /** The authority of the API before Android 2.0 (android.provider.Contacts). */
    static final String LEGACY_AUTHORITY = "contacts";

    /** What one address names. */
    static final class Table {
        /** The pattern that matched, for logs and tests. */
        final String pattern;
        final String[] columns;
        /** The MIME type getType answers; null when the provider has none. */
        final String type;
        /** A file (a photo, a vCard), opened rather than queried. */
        final boolean file;

        Table(String pattern, String[] columns, String type, boolean file) {
            this.pattern = pattern;
            this.columns = columns;
            this.type = type;
            this.file = file;
        }

        boolean isProviderStatus() {
            return pattern.equals("provider_status");
        }
    }

    private static final String ID = "_id";

    // --- column groups (ContactsContract's column interfaces) ---------------------------

    private static final String[] CONTACT_NAME = {"display_name_source", "display_name",
            "display_name_alt", "phonetic_name_style", "phonetic_name", "sort_key",
            "sort_key_alt"};
    private static final String[] CONTACT_OPTIONS = {"times_contacted", "last_time_contacted",
            "starred", "pinned", "custom_ringtone", "send_to_voicemail"};
    private static final String[] CONTACT = {"name_raw_contact_id", "photo_id",
            "photo_file_id", "photo_uri", "photo_thumb_uri", "in_default_directory",
            "in_visible_group", "is_user_profile", "has_phone_number", "lookup",
            "contact_last_updated_timestamp"};
    private static final String[] CONTACT_STATUS = {"contact_presence",
            "contact_chat_capability", "contact_status", "contact_status_ts",
            "contact_status_res_package", "contact_status_label", "contact_status_icon"};
    private static final String[] RAW_CONTACT = {"contact_id", "backup_id", "data_set",
            "account_type_and_data_set", "aggregation_mode", "deleted",
            "raw_contact_is_read_only", "raw_contact_is_user_profile", "metadata_dirty"};
    private static final String[] SYNC = {"account_name", "account_type", "sourceid",
            "version", "dirty", "sync1", "sync2", "sync3", "sync4"};
    static final String[] DATA = {"res_package", "mimetype", "hash_id",
            "raw_contact_id", "is_primary", "is_super_primary", "is_read_only", "data_version",
            "data1", "data2", "data3", "data4", "data5", "data6", "data7", "data8", "data9",
            "data10", "data11", "data12", "data13", "data14", "data15", "data_sync1",
            "data_sync2", "data_sync3", "data_sync4", "carrier_presence"};
    private static final String[] STATUS = {"mode", "status", "status_ts",
            "status_res_package", "status_label", "status_icon", "chat_capability"};
    private static final String[] DATA_USAGE = {"last_time_used", "times_used"};
    private static final String[] PHONE_LOOKUP = {"data_id", "contact_id", "number", "type",
            "label", "normalized_number"};
    private static final String[] GROUP = {"data_set", "account_type_and_data_set", "title",
            "res_package", "title_res", "notes", "system_id", "group_visible", "deleted",
            "should_sync", "auto_add", "favorites", "group_is_read_only"};
    private static final String[] PRESENCE = {"presence_data_id", "protocol",
            "custom_protocol", "im_handle", "im_account"};

    /** The columns of {@code groups}, in order, each once. */
    private static String[] cols(String[]... groups) {
        Set<String> out = new LinkedHashSet<>();
        for (String[] g : groups) {
            out.addAll(Arrays.asList(g));
        }
        return out.toArray(new String[0]);
    }

    private static String[] cols(String first, String[]... groups) {
        String[][] all = new String[groups.length + 1][];
        all[0] = new String[] {first};
        System.arraycopy(groups, 0, all, 1, groups.length);
        return cols(all);
    }

    static final String[] CONTACTS = cols(ID, CONTACT_NAME, CONTACT, CONTACT_OPTIONS,
            CONTACT_STATUS);
    static final String[] RAW_CONTACTS = cols(ID, RAW_CONTACT, CONTACT_OPTIONS, CONTACT_NAME,
            SYNC);
    /** The data rows joined with their raw contact and contact (DataColumnsWithJoins). */
    static final String[] DATA_JOINED = cols(ID, DATA, STATUS, RAW_CONTACT,
            new String[] {"account_name", "account_type", "sourceid", "version", "dirty"},
            CONTACT, CONTACT_NAME, CONTACT_OPTIONS, CONTACT_STATUS, DATA_USAGE);
    /** Contacts.Entity and RawContactsEntity: a raw contact's rows with the data's id. */
    static final String[] ENTITIES = cols(ID, new String[] {"data_id"}, DATA_JOINED);
    static final String[] PHONE_LOOKUPS = cols(ID, PHONE_LOOKUP, CONTACT, CONTACT_OPTIONS,
            CONTACT_NAME);
    static final String[] GROUPS = cols(ID, GROUP, SYNC);
    static final String[] GROUPS_SUMMARY = cols(GROUPS, new String[] {"summ_count",
            "summ_phones"});
    static final String[] SETTINGS = {"account_name", "account_type", "data_set",
            "should_sync", "ungrouped_visible", "any_unsynced", "summ_count", "summ_phones"};
    static final String[] AGGREGATION_EXCEPTIONS = {ID, "type", "raw_contact_id1",
            "raw_contact_id2"};
    static final String[] STATUS_UPDATES = cols(PRESENCE, STATUS);
    static final String[] DELETED_CONTACTS = {"contact_id", "contact_deleted_timestamp"};
    static final String[] DIRECTORIES = {ID, "packageName", "typeResourceId", "displayName",
            "authority", "accountType", "accountName", "exportSupport", "shortcutSupport",
            "photoSupport"};
    static final String[] PROVIDER_STATUS = {"status", "database_creation_timestamp"};
    /** ContactsContract.ProviderStatus.STATUS_NORMAL: there are contacts. */
    static final int STATUS_NORMAL = 0;
    /** ContactsContract.ProviderStatus.STATUS_EMPTY: no accounts and no contacts. */
    static final int STATUS_EMPTY = 2;

    // --- the legacy API (android.provider.Contacts) ----------------------------------

    private static final String[] PEOPLE_COLS = {"name", "phonetic_name", "display_name",
            "sort_string", "notes", "times_contacted", "last_time_contacted", "custom_ringtone",
            "send_to_voicemail", "starred", "photo_version"};
    private static final String[] PHONES_COLS = {"type", "label", "number", "number_key",
            "isprimary"};
    private static final String[] LEGACY_PRESENCE = {"im_protocol", "im_handle", "im_account",
            "mode", "status"};
    static final String[] PEOPLE = cols(ID, PEOPLE_COLS, new String[] {"primary_phone",
            "primary_email", "primary_organization"}, PHONES_COLS, LEGACY_PRESENCE);
    static final String[] LEGACY_PHONES = cols(ID, new String[] {"person"}, PHONES_COLS,
            PEOPLE_COLS);
    static final String[] CONTACT_METHODS = cols(ID, new String[] {"person", "kind", "type",
            "label", "data", "aux_data", "isprimary"}, PEOPLE_COLS);
    static final String[] ORGANIZATIONS = {ID, "person", "type", "label", "company", "title",
            "isprimary"};
    static final String[] LEGACY_GROUPS = {ID, "name", "notes", "should_sync", "system_id"};
    static final String[] GROUP_MEMBERSHIP = {ID, "person", "group_id", "group_sync_id",
            "group_sync_account", "group_sync_account_type", "name", "notes", "should_sync",
            "system_id"};
    static final String[] PHOTOS = {ID, "person", "local_version", "download_required",
            "exists_on_server", "sync_error", "data"};
    static final String[] EXTENSIONS = {ID, "person", "name", "value"};
    static final String[] LEGACY_SETTINGS = {ID, "_sync_account", "_sync_account_type", "key",
            "value"};
    static final String[] LEGACY_PRESENCE_TABLE = cols(ID, new String[] {"person"},
            LEGACY_PRESENCE, PEOPLE_COLS);

    private static final String DIR = "vnd.android.cursor.dir/";
    private static final String ITEM = "vnd.android.cursor.item/";

    private static final class Pattern {
        final String[] segments;
        final Table table;

        Pattern(String pattern, String[] columns, String type, boolean file) {
            this.segments = pattern.split("/");
            this.table = new Table(pattern, columns, type, file);
        }

        boolean matches(List<String> path) {
            if (path.size() != segments.length) {
                return false;
            }
            for (int i = 0; i < segments.length; i++) {
                String want = segments[i];
                String got = path.get(i);
                if (want.equals("*")) {
                    continue;
                }
                if (want.equals("#")) {
                    if (got.isEmpty() || !got.chars().allMatch(Character::isDigit)) {
                        return false;
                    }
                    continue;
                }
                if (!want.equals(got)) {
                    return false;
                }
            }
            return true;
        }
    }

    private static final List<Pattern> CURRENT = new ArrayList<>();
    private static final List<Pattern> LEGACY = new ArrayList<>();

    private static void table(String pattern, String[] columns, String type) {
        CURRENT.add(new Pattern(pattern, columns, type, false));
    }

    private static void file(String pattern, String type) {
        CURRENT.add(new Pattern(pattern, new String[0], type, true));
    }

    private static void legacy(String pattern, String[] columns, String type) {
        LEGACY.add(new Pattern(pattern, columns, type, false));
    }

    static {
        String contactDir = DIR + "contact";
        String contactItem = ITEM + "contact";
        String rawDir = DIR + "raw_contact";
        String rawItem = ITEM + "raw_contact";
        String dataDir = DIR + "data";
        String phoneDir = DIR + "phone_v2";
        String phoneItem = ITEM + "phone_v2";
        String emailDir = DIR + "email_v2";
        String emailItem = ITEM + "email_v2";
        String postalDir = DIR + "postal-address_v2";
        String postalItem = ITEM + "postal-address_v2";
        String entityDir = DIR + "raw_contact_entity";
        String vcard = "text/x-vcard";
        String jpeg = "image/jpeg";

        for (String p : new String[] {"contacts", "contacts/filter", "contacts/filter/*",
                "contacts/strequent", "contacts/strequent/filter", "contacts/strequent/filter/*",
                "contacts/frequent", "contacts/group/*", "contacts/enterprise",
                "contacts/filter_enterprise", "contacts/filter_enterprise/*"}) {
            table(p, CONTACTS, contactDir);
        }
        for (String p : new String[] {"contacts/#", "contacts/lookup/*",
                "contacts/lookup/*/#", "profile"}) {
            table(p, CONTACTS, contactItem);
        }
        table("contacts/#/suggestions", CONTACTS, contactDir);
        table("contacts/#/suggestions/*", CONTACTS, contactDir);
        for (String p : new String[] {"contacts/#/data", "contacts/lookup/*/data",
                "contacts/lookup/*/#/data", "profile/data"}) {
            table(p, DATA_JOINED, dataDir);
        }
        table("profile/data/#", DATA_JOINED, null);
        for (String p : new String[] {"contacts/#/entities", "contacts/lookup/*/entities",
                "contacts/lookup/*/#/entities", "profile/entities"}) {
            table(p, ENTITIES, entityDir);
        }
        table("contacts/#/stream_items", new String[] {ID}, null);
        for (String p : new String[] {"contacts/#/photo", "contacts/#/display_photo",
                "contacts/lookup/*/photo", "contacts/lookup/*/#/photo",
                "contacts/lookup/*/display_photo", "contacts/lookup/*/#/display_photo",
                "profile/photo", "profile/display_photo", "display_photo/#",
                "raw_contacts/#/display_photo", "profile/raw_contacts/#/display_photo"}) {
            file(p, jpeg);
        }
        for (String p : new String[] {"contacts/as_vcard/*", "contacts/as_multi_vcard/*",
                "profile/as_vcard"}) {
            file(p, vcard);
        }
        table("raw_contacts", RAW_CONTACTS, rawDir);
        table("raw_contacts/#", RAW_CONTACTS, rawItem);
        table("profile/raw_contacts", RAW_CONTACTS, rawDir);
        table("profile/raw_contacts/#", RAW_CONTACTS, rawItem);
        for (String p : new String[] {"raw_contacts/#/data", "profile/raw_contacts/#/data"}) {
            table(p, DATA_JOINED, dataDir);
        }
        for (String p : new String[] {"raw_contacts/#/entity", "profile/raw_contacts/#/entity",
                "raw_contact_entities", "raw_contact_entities_corp",
                "profile/raw_contact_entities"}) {
            table(p, ENTITIES, entityDir);
        }
        table("raw_contacts/#/stream_items", new String[] {ID}, null);
        table("data", DATA_JOINED, dataDir);
        // A data row's type is its row's MIME type; without rows there is none.
        table("data/#", DATA_JOINED, null);
        for (String p : new String[] {"data/phones", "data/phones/filter",
                "data/phones/filter/*", "data/phones/filter_enterprise",
                "data/phones/filter_enterprise/*", "data_enterprise/phones",
                "data/callables", "data/callables/filter", "data/callables/filter/*",
                "data/callables/filter_enterprise", "data/callables/filter_enterprise/*"}) {
            table(p, DATA_JOINED, phoneDir);
        }
        table("data/phones/#", DATA_JOINED, phoneItem);
        table("data/callables/#", DATA_JOINED, phoneItem);
        for (String p : new String[] {"data/emails", "data/emails/lookup",
                "data/emails/lookup/*", "data/emails/filter", "data/emails/filter/*",
                "data/emails/lookup_enterprise/*", "data/emails/filter_enterprise",
                "data/emails/filter_enterprise/*"}) {
            table(p, DATA_JOINED, emailDir);
        }
        table("data/emails/#", DATA_JOINED, emailItem);
        table("data/postals", DATA_JOINED, postalDir);
        table("data/postals/#", DATA_JOINED, postalItem);
        for (String p : new String[] {"data/contactables", "data/contactables/filter",
                "data/contactables/filter/*"}) {
            table(p, DATA_JOINED, null);
        }
        for (String p : new String[] {"phone_lookup/*", "phone_lookup_enterprise/*"}) {
            table(p, PHONE_LOOKUPS, DIR + "phone_lookup");
        }
        table("groups", GROUPS, DIR + "group");
        table("groups/#", GROUPS, ITEM + "group");
        table("groups_summary", GROUPS_SUMMARY, DIR + "group");
        table("aggregation_exceptions", AGGREGATION_EXCEPTIONS,
                DIR + "aggregation_exception");
        table("aggregation_exceptions/*", AGGREGATION_EXCEPTIONS,
                ITEM + "aggregation_exception");
        table("settings", SETTINGS, DIR + "setting");
        table("status_updates", STATUS_UPDATES, DIR + "status-update");
        table("status_updates/#", STATUS_UPDATES, ITEM + "status-update");
        table("profile/status_updates", STATUS_UPDATES, DIR + "status-update");
        table("deleted_contacts", DELETED_CONTACTS, null);
        table("deleted_contacts/#", DELETED_CONTACTS, null);
        table("directories", DIRECTORIES, DIR + "contact_directories");
        table("directories/#", DIRECTORIES, ITEM + "contact_directory");
        table("directories_enterprise", DIRECTORIES, DIR + "contact_directories");
        table("directories_enterprise/#", DIRECTORIES, ITEM + "contact_directory");
        table("provider_status", PROVIDER_STATUS, DIR + "provider_status");

        legacy("people", PEOPLE, DIR + "person");
        legacy("people/#", PEOPLE, ITEM + "person");
        legacy("people/filter/*", PEOPLE, DIR + "person");
        legacy("people/with_email_or_im_filter/*", PEOPLE, DIR + "person");
        legacy("deleted_people", PEOPLE, DIR + "person");
        legacy("people/#/phones", LEGACY_PHONES, DIR + "phone");
        legacy("people/#/contact_methods", CONTACT_METHODS, DIR + "contact-methods");
        legacy("people/#/organizations", ORGANIZATIONS, null);
        legacy("people/#/groupmembership", GROUP_MEMBERSHIP,
                DIR + "contactsgroupmembership");
        legacy("people/#/extensions", EXTENSIONS, DIR + "contact_extensions");
        legacy("phones", LEGACY_PHONES, DIR + "phone");
        legacy("phones/#", LEGACY_PHONES, ITEM + "phone");
        legacy("phones/filter/*", LEGACY_PHONES, DIR + "phone");
        legacy("contact_methods", CONTACT_METHODS, DIR + "contact-methods");
        legacy("contact_methods/#", CONTACT_METHODS, null);
        legacy("contact_methods/email", CONTACT_METHODS, DIR + "contact-methods");
        legacy("organizations", ORGANIZATIONS, null);
        legacy("organizations/#", ORGANIZATIONS, null);
        legacy("groups", LEGACY_GROUPS, DIR + "contactsgroup");
        legacy("groups/#", LEGACY_GROUPS, ITEM + "contactsgroup");
        legacy("deleted_groups", LEGACY_GROUPS, DIR + "contactsgroup");
        legacy("groupmembership", GROUP_MEMBERSHIP, DIR + "contactsgroupmembership");
        legacy("groupmembership/#", GROUP_MEMBERSHIP, ITEM + "contactsgroupmembership");
        legacy("groupmembershipraw", GROUP_MEMBERSHIP, DIR + "contactsgroupmembership");
        legacy("photos", PHOTOS, null);
        legacy("photos/#", PHOTOS, null);
        legacy("extensions", EXTENSIONS, DIR + "contact_extensions");
        legacy("extensions/#", EXTENSIONS, ITEM + "contact_extensions");
        legacy("settings", LEGACY_SETTINGS, null);
        legacy("presence", LEGACY_PRESENCE_TABLE, null);
        legacy("presence/#", LEGACY_PRESENCE_TABLE, null);
    }

    private ContactsTables() {
    }

    /**
     * What {@code path} (the address's decoded path segments) names under
     * {@code authority}, or null when it is not an address of the
     * provider.
     */
    static Table match(String authority, List<String> path) {
        List<Pattern> patterns;
        if (AUTHORITY.equals(authority)) {
            patterns = CURRENT;
        } else if (LEGACY_AUTHORITY.equals(authority)) {
            patterns = LEGACY;
        } else {
            return null;
        }
        for (Pattern p : patterns) {
            if (p.matches(path)) {
                return p.table;
            }
        }
        return null;
    }

    /**
     * The one row of {@code provider_status} in {@code columns}, with
     * {@code status}; the creation time of the database is
     * not known (null), and every other column asked for is null.
     */
    static Object[] providerStatusRow(String[] columns, int status) {
        Object[] row = new Object[columns.length];
        for (int i = 0; i < columns.length; i++) {
            if (columns[i].equals("status")) {
                row[i] = status;
            }
        }
        return row;
    }

    /** The columns of a query of {@code t}: those asked for, else the table's. */
    static String[] columns(Table t, String[] projection) {
        return projection != null && projection.length > 0 ? projection : t.columns;
    }
}
