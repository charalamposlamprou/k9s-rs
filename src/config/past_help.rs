//! Every help block k9s-rs has written at the top of a new config file
//! (`TEMPLATE` at an earlier version), oldest first, as in git history. A
//! file that starts with one of them exactly gets the current help when it
//! is next edited in k9s-rs ([`super::refresh_help`]). Never edit one: it
//! must match what is on disk, byte for byte.

pub const PAST_HELP: [&str; 6] = [
    // v0.11 to v0.13: the first, from when `e` in `:config` came in.
    r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched by glob on its name. For each key, the first
# matching section that sets it wins.
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# badge = "prod"
# badge_color = "red"
# readonly = true
# skin = "light"
# default_namespace = "payments"

# Stop or slow down changes. Empty or left out means any; entries are globs.
# Actions: delete kill edit shell scale restart cordon drain trigger rollback.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##,
    // v0.14 to v0.29: adds `update_check`.
    r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Look for a newer k9s-rs release once a day (GitHub's API, in the
# background; K9SRS_NO_UPDATE_CHECK also turns it off).
# update_check = true

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched by glob on its name. For each key, the first
# matching section that sets it wins.
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# badge = "prod"
# badge_color = "red"
# readonly = true
# skin = "light"
# default_namespace = "payments"

# Stop or slow down changes. Empty or left out means any; entries are globs.
# Actions: delete kill edit shell scale restart cordon drain trigger rollback.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##,
    // v0.30 to v0.35: adds the Argo CD guardrail actions (introduced in a70dd94,
    // squashed into ff002e3).
    r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Look for a newer k9s-rs release once a day (GitHub's API, in the
# background; K9SRS_NO_UPDATE_CHECK also turns it off).
# update_check = true

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched by glob on its name. For each key, the first
# matching section that sets it wins.
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# badge = "prod"
# badge_color = "red"
# readonly = true
# skin = "light"
# default_namespace = "payments"

# Stop or slow down changes. Empty or left out means any; entries are globs.
# Actions: delete kill edit shell scale restart cordon drain trigger rollback
# refresh sync terminate.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##,
    // v0.36: drops the context badges (introduced in 307acf2, squashed into
    // cbf0d27).
    r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Look for a newer k9s-rs release once a day (GitHub's API, in the
# background; K9SRS_NO_UPDATE_CHECK also turns it off).
# update_check = true

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched by glob on its name. For each key, the first
# matching section that sets it wins.
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# readonly = true
# skin = "light"
# default_namespace = "payments"

# Stop or slow down changes. Empty or left out means any; entries are globs.
# Actions: delete kill edit shell scale restart cordon drain trigger rollback
# refresh sync terminate.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##,
    r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Look for a newer k9s-rs release once a day (GitHub's API, in the
# background; K9SRS_NO_UPDATE_CHECK also turns it off).
# update_check = true

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched on its name: `*` is any text, `?` one character; the
# pattern must match the whole name, and case matters. For each key, the
# first matching section that sets it wins, so put exceptions first: here
# preprod contexts stay writable, other prod ones are read-only.
# [[context]]
# match = "*preprod*"
# readonly = false
#
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# readonly = true
# skin = "light"
# default_namespace = "payments"

# Stop or slow down changes. Empty or left out means any; entries are globs
# (as above).
# Actions: delete kill edit shell scale restart cordon drain trigger rollback
# refresh sync terminate promote abort retry.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##,
    // v0.44 to v0.46: adds helm_values (introduced in 1f5286f).
    r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Look for a newer k9s-rs release once a day (GitHub's API, in the
# background; K9SRS_NO_UPDATE_CHECK also turns it off).
# update_check = true

# What Helm values views (v, and D's values) hide until x: "secrets" (what
# looks like one: keys such as password, token, apiKey; env pairs named like
# them; keys' whole subtrees; PEM, JWT, URLs with a password, long random
# tokens), "strings" (every string) or "all" (every value). Per context too.
# helm_values = "secrets"

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched on its name: `*` is any text, `?` one character; the
# pattern must match the whole name, and case matters. For each key, the
# first matching section that sets it wins, so put exceptions first: here
# preprod contexts stay writable, other prod ones are read-only.
# [[context]]
# match = "*preprod*"
# readonly = false
#
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# readonly = true
# skin = "light"
# default_namespace = "payments"
# helm_values = "all"

# Stop or slow down changes. Empty or left out means any; entries are globs
# (as above).
# Actions: delete kill edit shell scale restart cordon drain trigger rollback
# refresh sync terminate promote abort retry.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##,
];
