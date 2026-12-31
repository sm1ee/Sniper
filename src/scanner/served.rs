//! What a server gives out that it should keep: files of a repository, the
//! sources of the app, a database or a bucket that is open, an answer for one
//! person out of a cache that all share, and a host whose service is gone.

use std::{borrow::Cow, cell::LazyCell, collections::HashSet, sync::LazyLock};

use aho_corasick::AhoCorasick;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::{bytes, Regex, RegexSet};
use serde_json::Value;

use super::{
    answer_as_json, credentials, is_binary_body, is_html_page_response, json_key_has_email_context,
    late, make_finding, next_char_boundary,
    quoted::is_kept_for_others,
    request_has_auth_cookie, response_mime_essence, response_sets_auth_cookie,
    should_ignore_structured_email,
    source_code::{brought_by, file_name, files_asked},
    truncate_evidence,
    words::{FirstWords, Of},
    AnswerAsJson, Late, ScannerFinding, Severity,
};
use crate::{
    model::{MessageRecord, TransactionRecord},
    scope::host_without_port,
};

pub(super) const REPOSITORY: &str = "Git repository exposed";
pub(super) const SHARED_CACHE: &str = "Answer for one person from a shared cache";
pub(super) const COUNTED: &str = "Personal data behind a number that can be counted up";
pub(super) const AS_A_SCRIPT: &str = "Personal data in a script that another site can load";
/// An answer about one person, and an error, are small.
const MAX_JSON_BYTES: usize = 128 * 1024;

pub(super) const PACKAGES: &str = "List of packages exposed";
const PACKAGES_ARE: &str = "It names the libraries of the app with their versions: look up which have known bugs. The folder of the project is served, so ask for its settings and its source code too.";
const DEPLOYMENT: &str = "Deployment file exposed";
const DEPLOYMENT_IS: &str = "It shows how the app is built and put on its servers: their names, the commands, and which secrets there are. The folder of the project is served, so ask for its settings and its source code too.";
const LOGIN: &str = "Login in a settings file exposed";
const LOGIN_IS: &str = "This file signs a program of the server in to another one: a database, a network or other servers.";
const LOG_IS: &str = "A server or application log is served at this path. Logs hold client addresses, requested URLs, errors and often tokens.";
const ENV: &str = r"\.env(?:\.(?:local|prod|production|dev|development|stage|staging|test|testing|qa|live|docker))?";
const SPRING: &str = r"(?:application|bootstrap)(?:-[\w-]+)?\.(?:properties|ya?ml)";
const COMPOSE: &str = r"(?:docker-)?compose(?:[.-][\w-]+)*\.ya?ml";

/// A file that no page names: the end of its name, a text that is near its
/// beginning, how much it matters, the title, and what it means. In the text,
/// SECRET is a name such as DB_PASS, and LITERAL a value that somebody wrote
/// there, which `${DB_PASS}` and `<your password>` are not. The first row that
/// fits counts, so the graver one of two is first.
const FILES: &[(&str, &str, Severity, &str, &str)] = &[
    (
        r"\.git/(?:head|orig_head|fetch_head|packed-refs|refs/.+)",
        r"\A(?:ref: refs/|# pack-refs|[0-9a-f]{40}\s)",
        Severity::High,
        REPOSITORY,
        "The repository of the site is served with it. Its objects give the source code and the history, with what was ever committed.",
    ),
    (
        r"\.git/logs/.+",
        r"\A[0-9a-f]{40} [0-9a-f]{40} ",
        Severity::High,
        REPOSITORY,
        "The repository of the site is served with it. This file has each commit with the name and the address of who made it, and the objects give the source code.",
    ),
    (
        r"\.git/index",
        r"\ADIRC",
        Severity::High,
        REPOSITORY,
        "The repository of the site is served with it. This file names each file, and the objects give their content.",
    ),
    (
        r"\.svn/wc\.db",
        r"\ASQLite format 3",
        Severity::High,
        "Subversion repository exposed",
        "The working copy of the site is served with it. This file names each file, and `.svn/pristine` gives their content.",
    ),
    (
        r"\.svn/entries",
        r"\A\d{1,2}\r?\n(?:\z|\r?\ndir\r?\n)",
        Severity::High,
        "Subversion repository exposed",
        "The working copy of the site is served with it. `.svn/wc.db` names each file, in an old one this file does, and the rest of the folder gives their content.",
    ),
    (
        r"\.hg/requires",
        r"\A(?:dotencode|revlogv1|fncache|generaldelta)",
        Severity::High,
        "Mercurial repository exposed",
        "The repository of the site is served with it, with the source code and the history.",
    ),
    (
        r"\.ds_store",
        r"\A\x00\x00\x00\x01Bud1",
        Severity::Low,
        ".DS_Store file exposed",
        "macOS lists the files of a folder in this file, those that no page names too.",
    ),
    (
        r"thumbs\.db",
        r"\A(?-u:\xD0\xCF\x11\xE0)",
        Severity::Low,
        "Thumbs.db file exposed",
        "Windows keeps small copies of the pictures of a folder in this file, those that were deleted too.",
    ),
    // Logins.
    (
        r"web\.config",
        r"\A(?:\x{FEFF}\s*)?<(?:\?xml|configuration)\b",
        Severity::High,
        "web.config file exposed",
        "This file has the settings of an IIS site, often with connection strings and the key that signs its sign-in cookies.",
    ),
    (
        ENV,
        r"(?m)\A[^<{]*^\s*(?:export )?SECRET\s*=\s*LITERAL",
        Severity::High,
        ".env file exposed",
        "This file has the settings of the app as variables, with passwords or keys among them. Try them where they belong, and sign a session with the key of the app.",
    ),
    (
        ENV,
        r"\A(?:\s*(?:#[^\n]*)?\n)*(?:(?:export )?[A-Za-z_]\w*\s*=[^\n]*(?:\n|\z)(?:\s*(?:#[^\n]*)?\n)*){2}",
        Severity::Medium,
        ".env file exposed",
        "This file has the settings of the app as variables: the names of its servers, and what it is run with.",
    ),
    (
        r"\.npmrc|\.yarnrc(?:\.yml)?",
        r#"(?m)(?:_authToken|_auth|_password|npmAuthToken)"?\s*[=:]\s*LITERAL"#,
        Severity::High,
        "Login of a package registry exposed",
        "This file signs in to the registry of the packages. Whoever has it reads the private ones, and can often publish one that the app then runs.",
    ),
    (
        r"\.docker/config\.json|\.dockercfg|\.dockerconfigjson",
        r#""auth"\s*:\s*"[A-Za-z0-9+/=]{8}"#,
        Severity::High,
        "Login of a Docker registry exposed",
        "`auth` is the name and the password in Base64. Whoever has it reads the images of the app, and can often replace them.",
    ),
    (
        r"\.kube/config|kubeconfig(?:\.ya?ml)?|kubernetes/admin\.conf",
        r"(?s)kind:\s*Config\b.*(?:token|client-key-data|password):\s*LITERAL",
        Severity::High,
        "Login of a Kubernetes cluster exposed",
        "This file names the server of the cluster and signs in to it, with a token or a key.",
    ),
    (
        r"\.git-credentials",
        r"(?m)^https?://[^\s:/@]+:[^\s/@]+@",
        Severity::High,
        "Login of a Git server exposed",
        "This file has a name and a password or a token. Whoever has it reads the repositories of that person, and can often write to them.",
    ),
    (
        r"[._]netrc",
        r"(?s)machine\s+\S+.*password\s+LITERAL",
        Severity::High,
        ".netrc file exposed",
        "This file has the names and passwords that a person of the server signs in to other servers with.",
    ),
    (
        r"\.my\.cnf|\.pgpass",
        r"(?m)^\s*password\s*=\s*LITERAL|\A[^\s:]+:(?:\d+|\*):[^\s:]*:[^\s:]+:LITERAL",
        Severity::High,
        "Login of a database exposed",
        "This file signs the command line tools in to the database.",
    ),
    (
        r"\.aws/credentials",
        r"(?i)aws_secret_access_key\s*=",
        Severity::High,
        "AWS credentials file exposed",
        "This file has the keys of an account of AWS.",
    ),
    (
        r"\.vscode/(?:sftp|ftp-sync)\.json|sftp-config\.json|\.ftpconfig|\.remote-sync\.json",
        r#""(?:password|passphrase|pass)"\s*:\s*"LITERAL"#,
        Severity::High,
        "Login of the web server exposed",
        "An editor puts files on the server with this login. Whoever has it can put a script there.",
    ),
    (
        r"tomcat-users\.xml",
        r#"<user\b[^>]*\bpassword="LITERAL"#,
        Severity::High,
        "tomcat-users.xml file exposed",
        "This file has names and passwords of Tomcat. One with the role `manager-gui` or `manager-script` can put an app on the server.",
    ),
    // Logins and keys, each in the words of its program.
    (
        r"(?:redis|sentinel|rclone|wpa_supplicant[\w-]*)\.conf|ipsec\.secrets",
        r#"(?m)^\s*(?:(?:requirepass|masterauth)\s+|(?:pass|psk)\s*=\s*)LITERAL|:\s*(?:PSK|EAP|XAUTH)\s+"[^"]"#,
        Severity::High,
        LOGIN,
        LOGIN_IS,
    ),
    (
        r"(?:inventory|hosts)(?:\.ini)?|(?:group|host)_vars/.+",
        r"\bansible_\w*pass(?:word)?\s*[=:]\s*LITERAL",
        Severity::High,
        LOGIN,
        LOGIN_IS,
    ),
    (
        r"winscp\.ini|[^/]*\.rdp|(?:sitemanager|recentservers|filezilla[\w-]*)\.xml",
        r"(?m)^Password=[0-9A-F]{8}|^password 51:b:[0-9A-Fa-f]{8}|<Pass(?:\s[^>]*)?>[^<\s]",
        Severity::High,
        LOGIN,
        "A person of the server signs in to another one with this file. Its password is only encoded, or encrypted with a key that the program has.",
    ),
    (
        r"(?:secrets?|credentials?|parameters)\.ya?ml|(?:group|host)_vars/.+",
        r"(?m)^\s*SECRET:[ \t]*LITERAL",
        Severity::High,
        "Settings with a password exposed",
        "This file has the settings of the app, with a password or a key among them.",
    ),
    (
        r"config/master\.key",
        r"\A[0-9a-f]{32}\s*\z",
        Severity::High,
        "Key of a Rails app exposed",
        "This key decrypts `config/credentials.yml.enc`, which has the passwords of the app and the key that signs its sessions.",
    ),
    (
        r"credentials\.xml",
        r"SystemCredentialsProvider\b",
        Severity::High,
        "Credentials of Jenkins exposed",
        "This file has the logins that Jenkins builds and deploys with. The files `master.key` and `hudson.util.Secret` in its folder `secrets` decrypt them.",
    ),
    (
        r"[^/]*\.ppk",
        r"\APuTTY-User-Key-File-\d",
        Severity::High,
        "Private key of PuTTY exposed",
        "Whoever has this key signs in to the servers that know it, unless a password encrypts it.",
    ),
    (
        r"[^/]*\.kdbx?",
        r"\A(?-u:\x03\xD9\xA2\x9A)",
        Severity::Medium,
        "KeePass database exposed",
        "This file has the passwords of a person. One password encrypts it, and it can be guessed offline.",
    ),
    (
        r"[^/]*\.(?:jks|keystore|p12|pfx)",
        r"\A(?s-u:\xFE\xED\xFE\xED|\x30(?:[\x00-\x7F]|\x81.|\x82..|\x83...)\x02\x01\x03)",
        Severity::Medium,
        "Key store exposed",
        "This file has a private key with its certificate. One password encrypts it, and it can be guessed offline.",
    ),
    (
        r"\.ssh/(?:authorized_keys2?|known_hosts|config)",
        r"(?m)^(?:[^\n#]* )?(?:ssh-(?:rsa|dss|ed25519)|ecdsa-sha2-[\w-]+) AAAA|^\s*(?i:host|match)\s+\S",
        Severity::Medium,
        "Folder .ssh exposed",
        "This file names who signs in to the server, or the servers that it signs in to. Ask for the keys beside it: `id_rsa` and `id_ed25519`.",
    ),
    (
        r"\.htdigest|[^/]*\.ldif",
        r"(?m)^[^\s:]+:[^\n:]+:[0-9a-f]{32}\s*$|^(?:userPassword|unicodePwd)::? ?\S{8}",
        Severity::High,
        "Password hash file exposed",
        "This file has the names of users and the hashes of their passwords. They can be guessed offline.",
    ),
    (
        r"[^/]*\.tfstate(?:\.backup)?",
        r#""terraform_version"\s*:"#,
        Severity::High,
        "Terraform state exposed",
        "This file has all that Terraform made, with its addresses, and the passwords of it in clear text.",
    ),
    (
        r"[^/]*\.tfvars",
        r"(?m)^\s*SECRET\s*=\s*LITERAL",
        Severity::High,
        "Terraform variables exposed",
        "This file has the values that Terraform makes the servers with, a password or a key among them.",
    ),
    (
        r"[^/]*\.ya?ml|vault|vault_pass[^/]*",
        r"\A\$ANSIBLE_VAULT;",
        Severity::Medium,
        "Ansible vault exposed",
        "This file has secrets that one password encrypts. It can be guessed offline.",
    ),
    (
        r"[^/]*\.ya?ml",
        r"(?m)^kind:\s*Secret\s*$(?s:.*)^(?:data|stringData):\s*\n\s+[\w.-]+:\s*LITERAL",
        Severity::High,
        "Kubernetes secret exposed",
        "The values below `data` are Base64 and not encrypted.",
    ),
    (
        r"[^/]*\.ya?ml",
        r"(?m)\A(?s:.*)^\s*apiVersion:(?s:.*)-\s*name:\s*SECRET\s*\n\s*value:\s*LITERAL",
        Severity::High,
        "Kubernetes manifest with a password exposed",
        "It shows how the app runs in its cluster, and a password or a key stands in it.",
    ),
    (
        COMPOSE,
        r#"(?m)^\s+-?\s*"?SECRET"?\s*[=:]\s*LITERAL"#,
        Severity::High,
        "Docker Compose file with a password exposed",
        "It names the services behind the app and their ports, and a password or a key stands in it.",
    ),
    (
        r"database\.ya?ml",
        r"(?m)^\s+password:[ \t]*LITERAL",
        Severity::High,
        "database.yml file exposed",
        "This file of a Ruby app has the name and the password of its database.",
    ),
    (
        SPRING,
        r"(?m)^\s*SECRET\s*[=:][ \t]*LITERAL",
        Severity::High,
        "Settings of a Spring app exposed",
        "This file has the settings of the app, with a password or a key among them.",
    ),
    (
        SPRING,
        r"(?m)^\s*(?:spring|server|management|logging)[.:]",
        Severity::Medium,
        "Settings of a Spring app exposed",
        "This file has the settings of the app: the names of its servers, and which endpoints of Actuator are open.",
    ),
    (
        r"appsettings(?:\.[\w-]+)?\.json",
        r#""ConnectionStrings"\s*:\s*\{\s*""#,
        Severity::High,
        "appsettings.json file exposed",
        "This file has the settings of an ASP.NET app, with the servers and the logins of its databases.",
    ),
    (
        r"\.(?:a|ba|z)?sh_history|\.(?:irb|mariadb|mysql|node_repl|php|psql|python|rediscli|sqlite)_history|fish_history",
        r"(?m)\A- cmd: |\A[^<{](?s:.*)^(?:sudo|cd|ls|ll|vim?|nano|git|ssh|scp|mysql|psql|docker|kubectl|cat|rm|mkdir|exit|curl|wget|export|systemctl|apt|apt-get|yum|npm|php|python3?|SELECT|select)\b|\A(?:cd|ls|git|sudo|ssh|vim?|SELECT|select) |\A: \d{10}:\d+;",
        Severity::High,
        "History of a shell exposed",
        "This file has the commands that somebody ran on the server: its paths, other servers, and the passwords that were typed as an option.",
    ),
    (
        r"[._]viminfo",
        r"\A# This viminfo file was generated by",
        Severity::High,
        "History of an editor exposed",
        "vim keeps in this file what somebody did on the server: the files that they opened, what they searched for, and the commands that they ran, with the passwords in them.",
    ),
    (
        r"\.idea/(?:datasources(?:\.local)?|webservers)\.xml|datasources\.xml",
        r"<data-source\b|<webServer\b",
        Severity::Medium,
        "Settings of an IDE exposed",
        "This file names a database or a server of the developers and who signs in there. The folder of the project is served, so ask for its other files.",
    ),
    // What the server is run with.
    (
        r"web-inf/[\w-]+\.xml",
        r"<(?:web-app|beans|faces-config|struts-config|servlet)\b",
        Severity::High,
        "Folder WEB-INF exposed",
        "Tomcat never gives this folder out. This file names the classes of the app: ask for them below `WEB-INF/classes/`, and for its settings there.",
    ),
    // By the document type or the namespace that it names.
    (
        r"[^/]*\.xml",
        r#"\A\x{FEFF}?\s*(?:<\?xml[^>]*>\s*)?(?:<!DOCTYPE\s+[\w-]+\s+PUBLIC\s+"-//(?:mybatis\.org|ibatis\.apache\.org|Hibernate|Apache Software Foundation//DTD (?:Struts|Tiles)|SPRING|Sun Microsystems, Inc\.//DTD (?:Web Application|Enterprise|JavaServer Faces))|<(?:beans|ejb-jar|entity-mappings|faces-config|hibernate-(?:configuration|mapping)|jboss-web|persistence|web-app|weblogic-web-app)\s[^>]*xmlns)"#,
        Severity::Medium,
        "Settings of a Java app exposed",
        "This file is a part of the app and names its classes, with its tables and queries or its addresses. The classes stand in the same folder, and turn back into source code.",
    ),
    (
        r"nginx\.conf|(?:conf\.d|sites-enabled|sites-available)/[^/]+",
        r"(?m)^\s*(?:server|http|events|upstream|location\s[^\n;{]+)\s*\{",
        Severity::Medium,
        "Settings of nginx exposed",
        "This file names the servers behind nginx, and the paths that it keeps closed.",
    ),
    (
        r"(?:httpd|apache2|httpd-[\w-]+|000-default|default-ssl)\.conf",
        r"(?m)^\s*(?:LoadModule|ServerRoot|DocumentRoot|<VirtualHost|<Directory)\b",
        Severity::Medium,
        "Settings of Apache exposed",
        "This file names the folders of the server, its modules, and what it keeps closed.",
    ),
    (
        r"php\.ini|\.user\.ini",
        r"(?m)^\s*(?:\[PHP\]|(?:engine|short_open_tag|disable_functions|open_basedir|expose_php|memory_limit|display_errors|upload_max_filesize|auto_prepend_file)\s*=)",
        Severity::Low,
        "Settings of PHP exposed",
        "This file says which functions are closed and which folders PHP may read.",
    ),
    (
        r"\.htaccess",
        r"(?m)^\s*(?:RewriteEngine|RewriteRule|RewriteCond|AuthUserFile|AuthType|Require|Order|Deny|Options|Header|ErrorDocument|AddType|AddHandler|php_value|php_flag|<IfModule|<Files)\b",
        Severity::Low,
        ".htaccess file exposed",
        "This file has the rules of Apache for a folder: hidden addresses, who may see them, and where the file with the passwords is.",
    ),
    // The app itself.
    (
        r"[^/]*\.(?:war|ear|jar)",
        r"\APK\x03\x04(?s-u:.)*(?:WEB|BOOT)-INF/",
        Severity::High,
        "Whole Java app exposed",
        "This file is the app as it is put on the server: its classes, which turn back into source code, and its settings.",
    ),
    // The names in it tell it, see `has_the_app`.
    (
        r"[^/]*\.(?:zip|tar)",
        r"\A(?s-u:PK\x03\x04|.{257}ustar)",
        Severity::High,
        ARCHIVE,
        OF_A_SERVER,
    ),
    (
        // A word and a day, and with a day whatever a tool adds: the name of
        // the site, `-others`. `backup-1.0.3.tgz` is a library of that name.
        concat!(
            r"(?:(?:www|public_html|web_?root|website|database|db-?dump|dump)[-_.]?|back-?ups?(?:[-_.][^/]*)?[-_.])",
            r"(?:\d{4}-\d\d-\d\d|\d\d\.\d\d\.\d{4}|\d{8,14})(?:[-_.][^/]+)?",
            r"\.(?:zip|tar|tgz|7z|rar|(?:tar\.)?(?:gz|bz2|xz))|",
            r"(?:www|wwwroot|htdocs|httpdocs|public_html|web_?root|website|back-?ups?|bak|database|db-?dump|dump)",
            r"(?:[-_.]?\d{4,14}(?:[-_.T]\d{1,6})*|[-_.](?:backup|bak|db|dump|files|full|latest|old|prod|production|site))*",
            r"\.(?:zip|tar|tgz|7z|rar|(?:tar\.)?(?:gz|bz2|xz))|[^/]*\.sql\.(?:zip|gz|bz2|xz)",
        ),
        r"\A(?s-u:PK\x03\x04|\x1F\x8B\x08|BZh[1-9]|\xFD7zXZ|7z\xBC\xAF|Rar!\x1A\x07)",
        Severity::Medium,
        ARCHIVE,
        "By its name, this archive has the files of the site or its database as they stand on the server: the source code, the settings with their passwords, the rows of each table.",
    ),
    (
        r"[^/]*\.(?:zip|tar)",
        r"\A(?s-u:PK\x03\x04|.{257}ustar)",
        Severity::Medium,
        ARCHIVE,
        WITH_AN_ENV,
    ),
    (
        r"[^/]*\.class",
        r"\A(?-u:\xCA\xFE\xBA\xBE\x00.\x00[\x2D-\xFF])",
        Severity::Medium,
        "Compiled Java code exposed",
        "A class turns back into source code, with the constants in it.",
    ),
    (
        r"bin/[^/]+\.dll",
        r"\AMZ",
        Severity::Medium,
        "Compiled .NET code exposed",
        "An assembly turns back into source code, with the constants in it.",
    ),
    (
        r"[^/]*\.pyc",
        r"\A(?s-u:..)\r\n",
        Severity::Medium,
        "Compiled Python code exposed",
        "This file turns back into source code, with the constants in it.",
    ),
    (
        r"[^/]*\.(?:db|db3|sqlite3?|s3db)",
        r"\ASQLite format 3\x00",
        Severity::High,
        "Database file exposed",
        "This is a whole database of SQLite, with every table and row.",
    ),
    (
        r"[^/]*\.(?:accdb|mdb|mv\.db|rdb)",
        r"\A(?s-u:\x00\x01\x00\x00Standard (?:ACE|Jet) DB|H:2,|REDIS\d{4})",
        Severity::High,
        "Database file exposed",
        "This is a whole database, with every table and row.",
    ),
    // HSQLDB keeps its tables as the statements that make them.
    (
        r"[^/]*\.script",
        r"(?m)^(?:SET DATABASE UNIQUE NAME |CREATE USER \S+ PASSWORD )",
        Severity::High,
        "Database dump exposed",
        "A file with the rows of a database is served at this path. It can hold every table's rows, including users and their password hashes.",
    ),
    (
        r"[^/]*\.sql",
        r"(?mi)^(?:INSERT INTO\s.*\bVALUES\b|COPY\s.*\sFROM stdin;)",
        Severity::High,
        "Database dump exposed",
        "A file with the rows of a database is served at this path. It can hold every table's rows, including users and their password hashes.",
    ),
    (
        r"[^/]*\.sql",
        r"(?mi)^\s*CREATE\s+(?:OR\s+REPLACE\s+)?(?:DEFINER\s*=\s*\S+\s+)?(?:FUNCTION|PROCEDURE|TABLE|TRIGGER|VIEW)\s",
        Severity::Low,
        "Database schema exposed",
        "This file has the tables of the app or the code that runs in its database, with every name that a query needs.",
    ),
    (
        r"[^/]*\.sw[a-p]",
        r"\Ab0VIM",
        Severity::Medium,
        "Backup copy of a file exposed",
        "vim keeps the lines of an open file in this one, with its whole path and the name of who edits it. `vim -r` gives the file back.",
    ),
    (
        r"[^/]*\.log(?:[.-]\d+)*|error_log",
        r#"(?m)^(?:\d{4}/\d\d/\d\d \d\d:\d\d:\d\d \[[a-z]+\] \d+#\d+: |(?:[DIWEF], \[[^\]\n]*\]\s+[A-Z]+ -- : (?:\[[\w-]+\] )*)?Started [A-Z]+ "/|\[\d{4}-\d\d-\d\d[ T][^\]\n]*\] [\w-]+\.[A-Z]+: |\[\d\d-[A-Z][a-z]{2}-\d{4} [^\]\n]*\] PHP |0 (?:info it worked|verbose cli) )"#,
        Severity::Medium,
        "Log file exposed",
        LOG_IS,
    ),
    // By its form: IIS, whatever writes a level behind the time, Django and
    // syslog.
    (
        r"[^/]*\.log(?:[.-][\d.-]+)?|(?:access|error)_log|catalina\.out|nohup\.out|syslog",
        concat!(
            r#"\A(?:\x{FEFF})?#(?:Software: Microsoft|Fields: (?:date )?time)"#,
            r#"|(?m)^\[?\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d(?:[.,]\d{3,9})?(?:Z|[+-]\d\d:?\d\d)?\]?[^\n]{0,100}?[^\w\n](?:TRACE|DEBUG|INFO|NOTICE|WARN(?:ING)?|ERROR|CRITICAL|FATAL)[^\w\n]"#,
            r#"|^\d\d-[A-Z][a-z]{2}-\d{4} \d\d:\d\d:\d\d\.\d{3} [A-Z]+ \["#,
            r#"|^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d \[[^\]\n]*\]\[[^\]\n]*\]\[[^\]\n]*\]\[(?:error|info|trace|warning)\]"#,
            r#"|^\[\d\d/[A-Z][a-z]{2}/\d{4} \d\d:\d\d:\d\d\] "[A-Z]+ /"#,
            r#"|^[A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d [\w.-]+ [\w./-]+(?:\[\d+\])?: "#,
            r#"|^\{[^\n]*"(?:level|severity)"\s*:[^\n]*"(?:message|msg)"\s*:"#,
        ),
        Severity::Medium,
        "Log file exposed",
        LOG_IS,
    ),
    // What the app is built from.
    (
        r"crontab|cron\.d/[^/]+",
        r"(?m)^\s*(?:(?:[\d*/,-]+\s+){5}|@(?:daily|hourly|monthly|reboot|weekly)\s+)\S",
        Severity::Low,
        DEPLOYMENT,
        DEPLOYMENT_IS,
    ),
    (
        r"\.gitlab-ci\.yml|\.travis\.yml|bitbucket-pipelines\.yml|azure-pipelines\.yml|\.circleci/config\.yml|\.github/workflows/[^/]+\.ya?ml",
        r"(?m)^\s*(?:stages|script|image|jobs|pipelines|steps|before_script):",
        Severity::Low,
        DEPLOYMENT,
        DEPLOYMENT_IS,
    ),
    (
        r"dockerfile(?:\.[\w-]+)?|jenkinsfile|vagrantfile|[^/]+\.tf",
        r#"(?m)^(?:FROM \S+|(?:pipeline|node(?:\([^)\n]*\))?) \{|Vagrant\.configure|(?:provider|resource|module|data|terraform)\b[ "\w-]*\{)"#,
        Severity::Low,
        DEPLOYMENT,
        DEPLOYMENT_IS,
    ),
    (
        r"[^/]*\.ya?ml",
        r"(?m)^- (?:name|hosts):[^\n]*\n(?:\s+[^\n]*\n)*?(?:- |\s+)(?:hosts|roles|tasks|become):|\A(?s:.*)^- hosts:",
        Severity::Low,
        DEPLOYMENT,
        DEPLOYMENT_IS,
    ),
    (
        r"ecosystem\.config\.c?js",
        r"\bapps\s*:\s*\[",
        Severity::Low,
        DEPLOYMENT,
        DEPLOYMENT_IS,
    ),
    (
        r"package\.json",
        r#""(?:express|koa|fastify|hapi|@hapi/hapi|@nestjs/core|mysql2?|pg|mongoose|mongodb|sequelize|typeorm|knex|jsonwebtoken|passport|nodemailer)"\s*:\s*""#,
        Severity::Low,
        PACKAGES,
        PACKAGES_ARE,
    ),
    (
        r"composer\.(?:json|lock)|vendor/composer/installed\.json",
        r#""(?:require|content-hash|version_normalized)"\s*:"#,
        Severity::Low,
        PACKAGES,
        PACKAGES_ARE,
    ),
    (
        r"gemfile(?:\.lock)?|yarn\.lock|pnpm-lock\.yaml|package-lock\.json|pipfile(?:\.lock)?|poetry\.lock|cargo\.lock|go\.mod",
        r#"(?m)^(?:GEM\r?$|source ['"]https?://|# yarn lockfile|__metadata:|lockfileVersion:|\s+"lockfileVersion"|\[\[?(?:source|package|packages)\]|\s+"_meta"|module \S+\r?$)"#,
        Severity::Low,
        PACKAGES,
        PACKAGES_ARE,
    ),
    (
        r"requirements\.txt",
        r"(?m)^[A-Za-z][\w.\[\]-]*\s*==\s*\d",
        Severity::Low,
        PACKAGES,
        PACKAGES_ARE,
    ),
    (
        r"build\.gradle(?:\.kts)?|pom\.xml",
        r"(?m)^\s*(?:plugins|dependencies)\s*\{|<project\b[^>]*maven",
        Severity::Low,
        PACKAGES,
        PACKAGES_ARE,
    ),
];

/// What answers a developer, or a tool of one: a text near its beginning, how
/// it begins, how much it matters, the title, and what it means. The address is
/// up to the server. A group of the pattern is what a finding shows.
const FOR_DEVELOPERS: &[(&str, &str, Severity, &str, &str)] = &[
    // The settings of a firewall, a router or a switch, by its first lines:
    // FortiGate, Cisco with those that speak alike, MikroTik, NetScaler, F5,
    // pfSense, Huawei, Juniper, Aruba, Palo Alto and EdgeOS.
    (
        "#config-version=",
        r"\A\s*(#config-version=[\w-]+)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "\nhostname ",
        r"(?m)\A[^<{]*?^(?:!|version \d+\.\d|Current configuration ?: |ASA Version \d|: Saved)[^<{]*?^(hostname \S+)\s*$",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "by RouterOS ",
        r"\A# [^\n]{8,40}(by RouterOS [\d.]+)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "#NS",
        r"\A(#NS\d+\.\d+ Build [\d.]+)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "#TMSH-VERSION: ",
        r"\A(#TMSH-VERSION: [\d.]+)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "sense>",
        r"\A\s*(?:<\?xml[^>]*>\s*)?(<(?:pf|opn)sense>)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "!Software Version V",
        r"\A[!#\s]*(!Software Version V\d+R\w+)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "\nsystem {",
        r"(?m)\A(?:(?:#|/\*)[^\n]*\n)*(version [\d.]+R[\w.-]+;)\s*\n(?s:.*?)^system \{",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "set version ",
        r"\A(?:#[^\n]*\n)*(set version [\d.]+[A-Z]\S*)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        " Configuration Editor; ",
        r"\A\s*(; \S+ Configuration Editor; Created)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "urldb=\"",
        r#"\A\s*(?:<\?xml[^>]*>\s*)?(<config version="[\d.]+" urldb=")"#,
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "\n    host-name ",
        r"\A(?:firewall|interfaces|nat|protocols|service|system|vpn) \{[^<]*?\n    (host-name \S+)",
        Severity::High,
        DEVICE,
        DEVICE_IS,
    ),
    (
        "\"utime\":",
        r#"\A\s*(\{"__meta":|\[)\{"id":"[^"]*","datetime":"[^"]*","utime":[\d.]+,"#,
        Severity::High,
        "Laravel Debugbar store exposed",
        "The store has the requests of every visitor, with their sessions, queries and log lines.",
    ),
    (
        "\"type\":\"request\"",
        r#"\A\s*\{("id":"[\d-]+[^"]*","version":1,"type":"request"),"time":"#,
        Severity::High,
        "Clockwork store exposed",
        "The store has the requests of every visitor, with their sessions, queries and log lines.",
    ),
    (
        "webSocketDebuggerUrl",
        r#"("webSocketDebuggerUrl"\s*:\s*"ws[^"]*)"#,
        Severity::High,
        DEBUGGER,
        DEBUGGER_IS,
    ),
    (
        "\"Protocol-Version\"",
        r#"("Browser"\s*:\s*"[^"]*",\s*"Protocol-Version")"#,
        Severity::High,
        DEBUGGER,
        DEBUGGER_IS,
    ),
    // Each argument ends with a NUL.
    (
        "\0",
        r"\A([\w./\\:-]{4,})(?:\x00[\t\x20-\x7e]*)*?\x00[-/][\t\x20-\x7e]*(?:\x00[\t\x20-\x7e]*)*\z",
        Severity::Medium,
        "Command line of the server exposed",
        "This is how the server was started, with every option. Passwords are often among them.",
    ),
    (
        "Full thread dump ",
        r"\A(?:[\d: -]+\r?\n)?(Full thread dump [^\n]{4,200}):\s*\n",
        Severity::Medium,
        "Java thread dump exposed",
        "It shows what each thread of the application is doing, its libraries, and the version of Java.",
    ),
    (
        "profile: ",
        r"\A(goroutine profile: total \d+|heap profile: \d+: \d+ \[)",
        Severity::Medium,
        "Go profile exposed",
        "It shows the functions that the server runs, and `/debug/pprof/cmdline` beside it how it was started.",
    ),
    // As JSON, and as `env` prints it. In a setting for a container the path
    // begins with a variable.
    (
        "\"PATH\"",
        r#""(?:COMPUTERNAME|HOME|HOSTNAME|LOGNAME|PWD|SHLVL|USER)"\s*:\s*"[^"]*",(?s:.*)("PATH"\s*:\s*"/[^"$]*bin)|("PATH"\s*:\s*"/[^"$]*bin)[^"$]*",(?s:.*)"(?:HOME|HOSTNAME|LOGNAME|PWD|SHLVL|USER)"\s*:"#,
        Severity::High,
        ENVIRONMENT,
        ENVIRONMENT_IS,
    ),
    (
        "PATH=/",
        r"\A(?:[A-Za-z_]\w*=[^\n]*\n){2,}(PATH=/[^\n]*bin)|\A(?:[A-Za-z_]\w*=[^\n]*\n)?(PATH=/[^\n]*bin)[^\n]*\n[A-Za-z_]\w*=",
        Severity::High,
        ENVIRONMENT,
        ENVIRONMENT_IS,
    ),
];
const ARCHIVE: &str = "Archive of the app exposed";
const OF_A_SERVER: &str = "This archive has the app as it stands on the server. By the names in it, its settings are there with their passwords, or a dump of its database.";
const WITH_AN_ENV: &str = "This archive has a file .env. One from a server has its settings there, a starter kit has an example of them.";
pub(super) const DEVICE: &str = "Settings of a network device exposed";
const DEVICE_IS: &str = "This file sets up a firewall, a router or a switch. It has the addresses and the rules of the network, the names of its administrators with their passwords, and the keys of its VPN. Most of these are only encoded, or are hashes that can be guessed offline.";
const DEBUGGER: &str = "Debugger exposed";
const DEBUGGER_IS: &str = "A debugger of Node.js or of a browser answers here. Whoever connects to its WebSocket runs code on that machine.";
const ENVIRONMENT: &str = "Environment of a process exposed";
const ENVIRONMENT_IS: &str =
    "These are the variables that the app was started with. They often have its passwords and keys.";

/// The names of `FILES` in one set, and the text of each.
static FILE_RULES: LazyLock<(RegexSet, Vec<Late<bytes::Regex>>)> = LazyLock::new(|| {
    const SECRET: &str =
        r"[\w.-]*(?i:passw|passwd|pwd|_pass\b|\bpass\b|secret|token|api_?key|private_?key)[\w.-]*";
    const LITERAL: &str = r#"["']?[^\s"'{$<#*]"#;
    let names = FILES.iter().map(|(name, ..)| format!(r"/(?:{name})\z"));
    let texts = FILES.iter().map(|(_, text, ..)| {
        let text = text.replace("SECRET", SECRET).replace("LITERAL", LITERAL);
        late(text)
    });
    (RegexSet::new(names).expect("valid"), texts.collect())
});

/// The page of a hosting service for a host that nobody has there: what it
/// says, and the hosts of the service itself.
static GONE: &[(&str, &str, &str)] = &[
    (
        "There isn't a GitHub Pages site here.",
        "GitHub Pages",
        "github.io",
    ),
    (
        "herokucdn.com/error-pages/no-such-app.html",
        "Heroku",
        "herokuapp.com",
    ),
    (
        "The gods are wise, but do not know of the site which you seek",
        "Pantheon",
        "pantheonsite.io",
    ),
    (
        "No settings were found for this company:",
        "Help Scout",
        "helpscoutdocs.com",
    ),
    (
        "Do you want to register <em>",
        "WordPress.com",
        "wordpress.com",
    ),
];

/// As much of a body as says what it is.
fn beginning(body: &str) -> &str {
    &body[..next_char_boundary(body, body.len().min(1024))]
}

/// The first 16 KB of a body, also of one that is kept as Base64.
pub(super) fn head(response: &MessageRecord) -> Cow<'_, [u8]> {
    const HEAD: usize = 16 * 1024;
    let body = &response.body_preview;
    if !is_binary_body(response) {
        return body.as_bytes()[..body.len().min(HEAD)].into();
    }
    let head = body.get(..body.len().min(HEAD) / 4 * 4).unwrap_or("");
    STANDARD.decode(head).unwrap_or_default().into()
}

/// Whether this is a table for people to learn with: its folder says so, and
/// nobody is in it.
pub(super) fn is_a_sample_of_data(record: &TransactionRecord, body: &str) -> bool {
    static FOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)/(?:(?:sample|example|dataset|course|tutorial|lesson)s?|learn)/")
            .expect("valid")
    });
    static OF_PEOPLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)passw|pwd|secret|token|e-?mail|phone|user|customer|session|\w@\w")
            .expect("valid")
    });
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    FOLDER.is_match(path) && !OF_PEOPLE.is_match(body)
}

/// The names at the beginning of a ZIP or a TAR: neither packs them.
fn names_in_an_archive(head: &[u8]) -> Vec<Cow<'_, str>> {
    let mut names = Vec::new();
    let mut at = 0;
    if head.starts_with(b"PK") {
        while let Some(next) = head[at..].windows(4).position(|it| it == b"PK\x03\x04") {
            at += next + 30;
            let Some(length) = head.get(at - 4..at - 2) else {
                break;
            };
            let length = usize::from(u16::from_le_bytes([length[0], length[1]]));
            names.extend(head.get(at..at + length).map(String::from_utf8_lossy));
            at = (at + length).min(head.len());
        }
        return names;
    }
    while let Some(block) = head.get(at..at + 512) {
        if &block[257..262] != b"ustar" {
            break;
        }
        let end = block[..100].iter().position(|it| *it == 0).unwrap_or(100);
        names.push(String::from_utf8_lossy(&block[..end]));
        let size = std::str::from_utf8(&block[124..135]).unwrap_or("");
        let size = usize::from_str_radix(size.trim(), 8).unwrap_or(0);
        at += 512 + size.div_ceil(512) * 512;
    }
    names
}

/// Whether the names in an archive are those of an app as it stands on a
/// server. A release has a folder of settings and an example of them too, so
/// they count below the folder that a server gives out, or by a name that no
/// release has.
fn has_the_app(head: &[u8]) -> bool {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?:^|/)(?:wp-config\.php|\.htpasswd|\.git/(?:HEAD|config|index)|id_(?:rsa|ed25519|ecdsa)|",
            // Rails, Magento and Drupal.
            r"config/master\.key|app/etc/env\.php|sites/[\w.-]+/settings\.php|",
            r"[\w-]*(?:backup|dump)\.sql|[\w-]*\d{4}[-_]?\d\d[-_]?\d\d[\w-]*\.sql|",
            r"(?:www|wwwroot|htdocs|httpdocs|public_html)/(?:.*/)?(?:web\.config|settings\.py|",
            r"(?:config|configuration)\.(?:inc|php)|(?:config|conf|settings)/[^/]+\.(?:inc|php|py|rb|ya?ml)|[\w-]+\.sql))$",
        ))
        .expect("valid names")
    });
    // It makes the tables of an app, and has nothing of them.
    static A_MIGRATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(?:^|/)(?:migrations?/(?:.*/)?[uv]?\d[^/]*|",
            // A module of Dolibarr.
            r"htdocs/(?:.*/)?sql/llx_[^/]*)\.sql$",
        ))
        .expect("valid names")
    });
    let names = names_in_an_archive(head);
    let has = |it: &str| names.iter().any(|name| name.contains(it));
    let has_joomla = || {
        let mut folders = names
            .iter()
            .filter_map(|it| it.strip_suffix("configuration.php"));
        folders.any(|it| has(&format!("{it}administrator/")))
    };
    names
        .iter()
        .any(|it| NAMES.is_match(it) && !is_of_a_sample(it) && !A_MIGRATION.is_match(it))
        || has_joomla()
        || has("appsettings.Production.json") && has("web.config")
}

/// Whether an archive that is no release has a file `.env`.
fn has_an_env(file: &str, names: &[Cow<'_, str>]) -> bool {
    static OF_A_RELEASE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[-_.]v?\d+\.\d+[^/]*$").expect("valid version"));
    static OF_A_DAY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{4}\.\d\d\.\d\d|\d\d\.\d\d\.\d{4}").expect("valid day"));
    const SETTINGS: &[&str] = &[".env", ".env.local", ".env.prod", ".env.production"];
    let is_one = |name: &str| SETTINGS.contains(&name.rsplit('/').next().unwrap_or(""));
    !(OF_A_RELEASE.is_match(file) && !OF_A_DAY.is_match(file))
        && names.iter().any(|it| is_one(it) && !is_of_a_sample(it))
}

fn is_of_a_sample(name: &str) -> bool {
    name.split('/').any(|it| {
        [
            "example",
            "examples",
            "fixtures",
            "node_modules",
            "sample",
            "samples",
            "test",
            "tests",
        ]
        .contains(&it)
    })
}

/// A file of `FILES`, by its address or by the name that the request asked
/// for, as `/download?file=../web.config` does.
fn left_behind(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    static A_PAGE: LazyLock<bytes::Regex> = LazyLock::new(|| {
        bytes::Regex::new(r"(?i)\A\s*<(?:!doctype html|html|head|body|title|h1|div|p|script)\b")
            .expect("valid")
    });
    // A login that is only shown as an example, and what SOPS wrote in place of a
    // variable or about itself.
    static NO_LOGIN: LazyLock<bytes::Regex> = LazyLock::new(|| {
        bytes::Regex::new(r"(?s)<!--.*?-->|(?m)^(?:\w+=ENC\[AES256_GCM,|sops_\w+=)[^\n]*(?:\n|\z)")
            .expect("valid")
    });
    if is_kept_for_others(record) {
        return None;
    }
    let (names, texts) = &*FILE_RULES;
    let head = LazyCell::new(|| {
        let head = head(response);
        NO_LOGIN.replace_all(&head, b"").into_owned()
    });
    // A request can name a thousand files, and a row says the same of them all.
    let mut tried = HashSet::new();
    let (row, name, file) = files_asked(record).into_iter().find_map(|(name, file)| {
        let rows = names.matches(&file_name(&file));
        if !rows.matched_any() {
            return None;
        }
        let mut rows = rows.iter().filter(|row| tried.insert(*row));
        let row = rows.find(|row| {
            !A_PAGE.is_match(&head)
                && texts[*row].is_match(&head)
                && match FILES[*row].4 {
                    OF_A_SERVER => has_the_app(&head),
                    WITH_AN_ENV => has_an_env(&file, &names_in_an_archive(&head)),
                    _ => true,
                }
        })?;
        Some((row, name, file))
    })?;
    let (_, _, severity, title, detail) = &FILES[row];
    if (title.starts_with("Database ") || *title == ARCHIVE)
        && (is_a_sample_of_data(record, &response.body_preview)
            // The files of a repository, as its host packs them.
            || record.path.contains("/archive/refs/"))
    {
        return None;
    }
    let detail = format!(
        "{detail}{}",
        brought_by(name.as_deref(), &file).unwrap_or_default()
    );
    let severity = severity.clone();
    let evidence = truncate_evidence(&file, 120);
    Some(make_finding(
        record, severity, "info", *title, detail, evidence,
    ))
}

/// What each endpoint of `FOR_DEVELOPERS` needs near its form.
pub(super) fn near_developers() -> impl Iterator<Item = &'static str> {
    FOR_DEVELOPERS.iter().map(|(near, ..)| *near)
}

/// An endpoint of `FOR_DEVELOPERS`.
fn for_developers(
    record: &TransactionRecord,
    response: &MessageRecord,
    words: &FirstWords,
) -> Option<ScannerFinding> {
    static RULES: LazyLock<(AhoCorasick, Vec<Late<bytes::Regex>>)> = LazyLock::new(|| {
        let forms = FOR_DEVELOPERS.iter().map(|it| late(it.1.to_string()));
        let near = AhoCorasick::new(near_developers()).expect("valid");
        (near, forms.collect())
    });
    // One in Base64 is read as what it is.
    if !is_binary_body(response) && !words.has(Of::Developers)
        || is_html_page_response(response)
        || is_kept_for_others(record)
    {
        return None;
    }
    let (near, forms) = &*RULES;
    let head = head(response);
    let mut tried = HashSet::new();
    let mut rows = near
        .find_overlapping_iter(&*head)
        .map(|it| it.pattern().as_usize());
    let (row, shown) = rows.find_map(|row| {
        let shown = tried.insert(row).then(|| forms[row].captures(&head))??;
        Some((
            row,
            shown.iter().skip(1).flatten().next()?.as_bytes().to_vec(),
        ))
    })?;
    let (_, _, severity, title, detail) = &FOR_DEVELOPERS[row];
    let shown = String::from_utf8_lossy(&shown);
    Some(make_finding(
        record,
        severity.clone(),
        "info",
        *title,
        *detail,
        truncate_evidence(shown.trim(), 120),
    ))
}

pub(super) fn check(
    record: &TransactionRecord,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let Some(response) = &record.response else {
        return;
    };
    let status = record.status.unwrap_or(0);
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    if status == 200 {
        if let Some(file) = left_behind(record, response) {
            // Two rules know a dump and a log by what they have, and the map
            // knows some of these files.
            if !findings.iter().any(|it| it.title == file.title) {
                findings.push(file);
            }
        } else if is_a_backup(&path.to_ascii_lowercase()) && !is_html_page_response(response) {
            findings.extend(backup(record, path, findings));
        }
        findings.extend(for_developers(record, response, words));
    }
    if is_binary_body(response) {
        return;
    }
    if status == 200 {
        source_map(record, response, findings);
        findings.extend(open_database(record, response, path));
    }
    findings.extend(suggested_fields(record, response));
    findings.extend(open_bucket(record, response));
    findings.extend(gone(record, response));
}

/// The copy that an editor or a person left beside a script or its settings,
/// which the server gives out as text.
fn is_a_backup(path: &str) -> bool {
    let copy = [".bak", ".old", ".orig", ".save", ".swp", ".copy", "~", ".1"];
    let name = path.rsplit('/').next().unwrap_or("");
    let name = copy.iter().find_map(|end| name.strip_suffix(end));
    name.and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            matches!(
                extension,
                "php"
                    | "jsp"
                    | "asp"
                    | "aspx"
                    | "py"
                    | "rb"
                    | "pl"
                    | "cgi"
                    | "config"
                    | "conf"
                    | "yml"
                    | "yaml"
                    | "ini"
                    | "env"
                    | "properties"
                    | "sql"
            )
        })
}

fn backup(
    record: &TransactionRecord,
    path: &str,
    found: &[ScannerFinding],
) -> Option<ScannerFinding> {
    // The rule for source code says more of it.
    if found
        .iter()
        .any(|it| it.title.ends_with("source code in response"))
    {
        return None;
    }
    Some(make_finding(
        record,
        Severity::Medium,
        "info",
        "Backup copy of a file exposed",
        "A copy of a script or of its settings is served as text. It can have the source code, and passwords.",
        path,
    ))
}

/// A source map that holds the sources, and not only of libraries.
fn source_map(
    record: &TransactionRecord,
    response: &MessageRecord,
    findings: &mut Vec<ScannerFinding>,
) {
    let body = &response.body_preview;
    if !beginning(body).contains("\"version\"") || !body.contains("\"sourcesContent\"") {
        return;
    }
    let Some(map) = crate::source_maps::of(response) else {
        return;
    };
    let mut files = map.files;
    // Styles hold no code worth a look.
    let is_style = |name: &str| {
        [".css", ".scss", ".sass", ".less"]
            .iter()
            .any(|end| name.ends_with(end))
    };
    files.retain(|file| !file.library && !is_style(&file.name));
    let own = files.len();
    let count = if own == 1 { "file" } else { "files" };
    let Some(first) = files.first() else {
        return;
    };
    findings.push(make_finding(
        record,
        Severity::Low,
        "info",
        "Source map with the original source",
        format!(
            "This source map has the code of {own} {count} of the app as it was written, with \
             its comments and the endpoints it knows."
        ),
        truncate_evidence(&first.source, 120),
    ));
    let secret = credentials::in_a_source_map(record, &files, findings);
    findings.extend(secret);
}

/// GraphQL that corrects the name of a field, and so names it.
fn suggested_fields(
    record: &TransactionRecord,
    response: &MessageRecord,
) -> Option<ScannerFinding> {
    static SUGGESTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:Cannot query field|Unknown argument|Unknown type|is not defined by type)[^{}]{1,300}Did you mean [^{}]{1,300}\?"#)
            .expect("valid")
    });
    let body = &response.body_preview;
    if body.len() > MAX_JSON_BYTES
        || !body.contains("Did you mean ")
        || !body.contains("\"errors\"")
    {
        return None;
    }
    let shown = SUGGESTION.find(body)?;
    Some(make_finding(
        record,
        Severity::Info,
        "info",
        "GraphQL suggests the names of fields",
        "The server names the fields that are near a wrong one, so its schema can be guessed also where introspection is off.",
        truncate_evidence(shown.as_str(), 200),
    ))
}

/// A Firebase database that answered without a sign-in.
fn open_database(
    record: &TransactionRecord,
    response: &MessageRecord,
    path: &str,
) -> Option<ScannerFinding> {
    let host = host_without_port(&record.host).to_ascii_lowercase();
    if !(host.ends_with(".firebaseio.com") || host.ends_with(".firebasedatabase.app"))
        || !path.ends_with(".json")
        || record.request.header_value("authorization").is_some()
        || ["auth=", "access_token="]
            .iter()
            .any(|key| record.path.contains(key))
        || !response.body_preview.trim_start().starts_with(['{', '['])
    {
        return None;
    }
    let written = !matches!(record.method.as_str(), "GET" | "HEAD" | "OPTIONS");
    let (severity, title, detail) = if written {
        (
            Severity::High,
            "Firebase database lets anyone write",
            "The database took a change from a request without a sign-in.",
        )
    } else {
        (
            Severity::Medium,
            "Firebase database lets anyone read",
            "The database gave this to a request without a sign-in. Its rules may leave more open: `/.json` asks for all of it.",
        )
    };
    Some(make_finding(record, severity, "info", title, detail, path))
}

pub(super) const OPEN_BUCKET: &str = "Storage bucket lets anyone write";

/// The access list of a bucket that everybody may write to, or change.
fn open_bucket(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    static GRANT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"global/A(?:ll|uthenticated)Users</URI>\s*</Grantee>\s*<Permission>(?:WRITE|WRITE_ACP|FULL_CONTROL)</Permission>")
            .expect("valid")
    });
    let body = &response.body_preview;
    if !beginning(body).contains("<AccessControlPolicy") {
        return None;
    }
    Some(make_finding(
        record,
        Severity::High,
        "info",
        OPEN_BUCKET,
        "The access list of this bucket lets everybody write files to it or change the list.",
        GRANT.find(body)?.as_str(),
    ))
}

/// A host that leads to a service where nobody has it any more. Whoever takes
/// it there serves this host.
fn gone(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    if record.status != Some(404) || record.is_sent_by_sniper() {
        return None;
    }
    let body = &response.body_preview;
    let head = &body[..next_char_boundary(body, body.len().min(32 * 1024))];
    let host = host_without_port(&record.host).to_ascii_lowercase();
    let bucket = "<Code>NoSuchBucket</Code>";
    let (evidence, service) =
        if head.contains(bucket) && response.header_value("x-amz-request-id").is_some() {
            (bucket, "Amazon S3")
        } else {
            let (shown, service, _) = GONE
                .iter()
                .find(|(shown, _, own)| head.contains(shown) && !host.ends_with(own))?;
            (*shown, *service)
        };
    Some(make_finding(
        record,
        Severity::Medium,
        "info",
        "Host leads to a service where nobody has it",
        format!(
            "{service} answers that it does not know this host. Whoever sets it up there may \
             serve pages and scripts under this name, and get the cookies of its site."
        ),
        evidence,
    ))
}

/// The header by which a cache that people share says that it had the answer.
fn from_a_shared_cache(response: &MessageRecord) -> Option<String> {
    let hit = |name: &str, value: &str| match name {
        "x-cache" | "cf-cache-status" | "x-proxy-cache" | "x-cache-status" | "x-varnish-cache"
        | "x-drupal-cache" | "x-nginx-cache" | "x-litespeed-cache" | "x-vercel-cache" => {
            let value = value.to_ascii_lowercase();
            value
                .split(|it: char| !it.is_ascii_alphabetic())
                .any(|it| it == "hit")
        }
        "age" => value.trim().parse::<u64>().is_ok_and(|seconds| seconds > 0),
        _ => false,
    };
    let headers = response.headers.iter();
    let name = headers.map(|it| (it.name.to_ascii_lowercase(), it));
    let (_, header) = name.into_iter().find(|(name, it)| hit(name, &it.value))?;
    Some(format!(
        "{}: {}",
        header.name,
        truncate_evidence(&header.value, 80)
    ))
}

/// Whether an answer can have what `personal` looks for: most have no address
/// and none of its names, and then need not be read. An escape can hide either.
fn may_be_personal(body: &str) -> bool {
    static SIGNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)@|\\u|mobile|phone|birth|d[^a-z0-9]?o[^a-z0-9]?b").expect("valid")
    });
    SIGNS.is_match(body)
}

/// What an answer in JSON says of a person, beyond a name.
fn personal(json: &Value) -> Option<&'static str> {
    let mut rest = vec![(None, json)];
    while let Some((key, value)) = rest.pop() {
        match value {
            Value::String(text) => {
                let key: &str = key.unwrap_or("");
                let name: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
                let name = name.to_ascii_lowercase();
                let digits = text.bytes().filter(u8::is_ascii_digit).count();
                let masked = text.contains('*');
                match name.as_str() {
                    _ if masked => {}
                    _ if text.contains('@')
                        && json_key_has_email_context(key)
                        && !should_ignore_structured_email(text) =>
                    {
                        return Some("an email address")
                    }
                    "mobile" | "mobilenumber" | "mobileno" | "mobilephone" | "cellphone"
                    | "phonenumber" | "userphone" | "phoneno"
                        if digits >= 9 =>
                    {
                        return Some("a phone number")
                    }
                    "birthday" | "birthdate" | "dateofbirth" | "birth" | "dob" if digits >= 6 => {
                        return Some("a date of birth")
                    }
                    _ => {}
                }
            }
            Value::Array(items) => rest.extend(items.iter().map(|item| (key, item))),
            Value::Object(fields) => {
                rest.extend(fields.iter().map(|(name, it)| (Some(name.as_str()), it)));
            }
            _ => {}
        }
    }
    None
}

pub(super) fn personal_in(response: &MessageRecord, json: &AnswerAsJson) -> Option<&'static str> {
    let body = response.body_preview.trim_start();
    let may_be = body.len() <= MAX_JSON_BYTES
        && body.starts_with(['{', '['])
        && !is_binary_body(response)
        && may_be_personal(body);
    may_be
        .then(|| answer_as_json(json, body))?
        .and_then(personal)
}

/// JSONP: an answer in JSON as the call of a function that the address names.
/// Any site can load a script, and its own function gets the answer.
fn as_a_script(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*(?:/\*\*/\s*)?(?-u:typeof [\w.$\[\]]{1,128} ?===? ?["']function["'] ?&& ?)?((?-u:[\w.$\[\]]){1,128})\("#)
            .expect("valid call")
    });
    let body = &response.body_preview;
    if body.len() > MAX_JSON_BYTES
        || !response_mime_essence(response).ends_with("javascript")
        || is_binary_body(response)
        || !request_has_auth_cookie(record)
    {
        return None;
    }
    let call = CALL.captures(body)?;
    let (_, query) = record.path.split_once('?')?;
    if !url::form_urlencoded::parse(query.as_bytes()).any(|(_, value)| value == call[1]) {
        return None;
    }
    let sent = &body[call.get(0)?.end()..body.rfind(')')?.max(call.get(0)?.end())];
    if !may_be_personal(sent) {
        return None;
    }
    let has = personal(&serde_json::from_str(sent).ok()?)?;
    Some(make_finding(
        record,
        Severity::Medium,
        "auth",
        AS_A_SCRIPT,
        format!(
            "The answer has {has}, and it is a script that calls {}, a name from the address. A \
             page of any site can load it and read what it has of whoever opens that page, where \
             the browser sends the cookies.",
            &call[1]
        ),
        &call[0],
    ))
}

/// The number in the path of an endpoint, as `42` in `/users/42/orders`.
fn number_in(path: &str) -> Option<&str> {
    path.split('/').find(|part| {
        (1..=10).contains(&part.len())
            && part.bytes().all(|byte| byte.is_ascii_digit())
            // A day, as an archive has it: 20261224.
            && !(part.len() == 8 && (part.starts_with("19") || part.starts_with("20")))
    })
}

/// An answer about one person, where another could get it: a cache kept it, or
/// its address has a number that can be counted up.
pub(super) fn check_who_gets_it(
    record: &TransactionRecord,
    json: &AnswerAsJson,
    findings: &mut Vec<ScannerFinding>,
) {
    let Some(response) = &record.response else {
        return;
    };
    let signed_in =
        request_has_auth_cookie(record) || record.request.header_value("authorization").is_some();
    if !signed_in || record.status != Some(200) || !record.method.eq_ignore_ascii_case("GET") {
        return;
    }
    let cached = from_a_shared_cache(response);
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    let number = number_in(path);
    let sets_session = cached.is_some() && response_sets_auth_cookie(response, record.started_at);
    let has = (cached.is_some() || number.is_some())
        .then(|| personal_in(response, json))
        .flatten();
    findings.extend(as_a_script(record, response));
    if let Some((evidence, has)) = cached.zip(if sets_session {
        Some("the cookie of a session")
    } else {
        has
    }) {
        findings.push(make_finding(
            record,
            Severity::Medium,
            "auth",
            SHARED_CACHE,
            format!(
                "The answer has {has}, and a cache that people share says that it had it. Ask for \
                 the same address without the sign-in: if this comes again, anyone gets it."
            ),
            evidence,
        ));
    }
    if let Some((number, has)) = number.zip(has) {
        findings.push(make_finding(
            record,
            Severity::Info,
            "auth",
            COUNTED,
            format!(
                "The answer has {has}, and its address has the number {number}. Check access shows \
                 whether another sign-in gets it as well."
            ),
            truncate_evidence(path, 120),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    struct Asked<'a> {
        method: &'a str,
        host: &'a str,
        path: &'a str,
        status: u16,
        request: &'a [(&'a str, &'a str)],
        response: &'a [(&'a str, &'a str)],
        body: &'a [u8],
    }

    const ASKED: Asked = Asked {
        method: "GET",
        host: "shop.example.com",
        path: "/",
        status: 200,
        request: &[],
        response: &[],
        body: b"",
    };

    fn listed(asked: Asked) -> Vec<(String, Severity)> {
        let found = scanned(asked).into_iter();
        found.map(|it| (it.title, it.severity)).collect()
    }

    fn scanned(asked: Asked) -> Vec<ScannerFinding> {
        let headers = |list: &[(&str, &str)]| {
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in list {
                let name: axum::http::HeaderName = name.parse().unwrap();
                headers.append(name, value.parse().unwrap());
            }
            headers
        };
        let message =
            |list, body| MessageRecord::from_headers_and_body(&headers(list), body, 1024 * 1024);
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            asked.method.into(),
            "https".into(),
            asked.host.into(),
            asked.path.into(),
            Some(asked.status),
            1,
            message(asked.request, b""),
            Some(message(asked.response, asked.body)),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = matches!(rule.as_str(), "info" | "auth");
        }
        scan_transaction(&record, &config)
    }

    fn check(asked: Asked, expected: Option<(&str, Severity)>) {
        let why = format!("{} {}{}", asked.status, asked.host, asked.path);
        let body = String::from_utf8_lossy(&asked.body[..asked.body.len().min(120)]).into_owned();
        let expected: Vec<_> = expected
            .map(|(title, it)| (title.to_string(), it))
            .into_iter()
            .collect();
        assert_eq!(listed(asked), expected, "{why} {body}");
    }

    /// One that is not is only told once an answer has the words before it.
    #[test]
    fn every_late_pattern_is_valid() {
        FILE_RULES.1.iter().for_each(|it| {
            it.is_match(b"");
        });
        for (_, form, ..) in FOR_DEVELOPERS {
            assert!(bytes::Regex::new(form).is_ok(), "{form}");
        }
    }

    #[test]
    fn a_file_that_was_left_behind_is_told_by_its_name_and_its_beginning() {
        const PAGE: &[(&str, &str)] = &[("content-type", "text/html")];
        const FILE: &[(&str, &str)] = &[("content-type", "application/octet-stream")];
        const TEXT: &[(&str, &str)] = &[("content-type", "text/plain")];
        let index = b"DIRC\0\0\0\x02\0\0\0\x05a file of the index follows";
        let store = b"\0\0\0\x01Bud1\0\0\x10\0\0\0\x08\0a list of names";
        let config = b"<?xml version=\"1.0\"?><configuration/>";
        let backup = Some(("Backup copy of a file exposed", Severity::Medium));
        for (path, status, response, body, expected) in [
            (
                "/.git/HEAD",
                200,
                TEXT,
                &b"ref: refs/heads/main\n"[..],
                Some((REPOSITORY, Severity::High)),
            ),
            (
                "/app/.git/index",
                200,
                FILE,
                index,
                Some((REPOSITORY, Severity::High)),
            ),
            (
                "/.DS_Store",
                200,
                FILE,
                store,
                Some((".DS_Store file exposed", Severity::Low)),
            ),
            (
                "/.svn/wc.db",
                200,
                FILE,
                b"SQLite format 3\0\x10\0\x01\x01\0",
                Some(("Subversion repository exposed", Severity::High)),
            ),
            (
                "/web.config",
                200,
                TEXT,
                config,
                Some(("web.config file exposed", Severity::High)),
            ),
            ("/settings.php.bak", 200, TEXT, b"$db = 1;", backup.clone()),
            (
                "/app/database.yml~",
                200,
                TEXT,
                b"production:\n  host: db",
                backup,
            ),
            // The page that a server gives for any address, a refusal, and
            // names that are only near.
            ("/.git/HEAD", 200, PAGE, b"<html>Home</html>", None),
            (
                "/.git/index",
                200,
                FILE,
                b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR",
                None,
            ),
            ("/.git/HEAD", 403, TEXT, b"ref: refs/heads/main\n", None),
            ("/web.config", 200, PAGE, b"<html>Home</html>", None),
            ("/settings.php.bak", 200, PAGE, b"<html>Home</html>", None),
            ("/settings.php.bak", 404, TEXT, b"not found", None),
            ("/releases/app-2.1", 200, TEXT, b"notes", None),
            ("/images/photo.png.old", 200, TEXT, b"photo", None),
            ("/docs/git/HEAD", 200, TEXT, b"ref: refs/heads/main\n", None),
        ] {
            check(
                Asked {
                    path,
                    status,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
        // As source code it is one finding, not two.
        let found = listed(Asked {
            path: "/index.php.bak",
            response: TEXT,
            body: b"<?php\n$db = new PDO($dsn, $user, $pass);\necho $db->query('select 1');\n?>",
            ..ASKED
        });
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].0.contains("source code"), "{found:?}");
    }

    #[test]
    fn a_file_of_a_project_or_of_a_server_is_told_by_its_name_and_its_text() {
        use Severity::{High, Low, Medium};
        const HASH: &str = "5962c2695666fa77e2144327cc045c11fb629a21";
        let zero = "0".repeat(40);
        let (env, web) = (".env file exposed", "web.config file exposed");
        let (compose, spring) = (
            "Docker Compose file with a password exposed",
            "Settings of a Spring app exposed",
        );
        let (log, copy) = ("Log file exposed", "Backup copy of a file exposed");
        let logs = format!("{zero} {HASH} ann <ann@example.com> 1 +0900\tcommit: a\n");
        let head = format!("{HASH}\n");
        let config = "<?xml version=\"1.0\"?>\n<configuration/>";
        let user = "<user username=\"ann\" password=\"made-up-word\" roles=\"manager-gui\"/>";
        let commented = format!("<tomcat-users>\n<!-- {user} -->\n</tomcat-users>");
        let (user, kube) = (
            format!("<tomcat-users>\n{user}\n</tomcat-users>"),
            "apiVersion: v1\nkind: Config\nusers:\n- name: ann\n  user:\n    token: ",
        );
        let secret = "apiVersion: v1\nkind: Secret\nmetadata:\n  name: db\ndata:\n  password: ";
        let deployment =
            "apiVersion: apps/v1\nkind: Deployment\nenv:\n- name: DB_PASSWORD\n  value: ";
        let service = "services:\n  db:\n    environment:\n      MYSQL_ROOT_PASSWORD: ";
        let with = |start: &str, value: &str| format!("{start}{value}\n");
        let of_sops = |plain: &str| {
            let value = "ENC[AES256_GCM,data:8f2k,iv:3bT7yN5cVg==,tag:x9mZ1Yt2,type:str]";
            format!("DB_PASSWORD={value}\n#{value}\nPORT={value}\n{plain}sops_age__list_0__map_recipient=age1made\nsops_mac={value}\nsops_version=3.9.0\n")
        };
        for (path, body, expected) in [
            ("/.git/HEAD", &*head, Some((REPOSITORY, High))),
            ("/.git/logs/HEAD", &logs, Some((REPOSITORY, High))),
            ("/.git/HEAD", "main\n", None),
            (
                "/.svn/entries",
                "12\n",
                Some(("Subversion repository exposed", High)),
            ),
            ("/.svn/entries", "12 entries\n", None),
            ("/thumbs.db", "not one\n", None),
            // Settings.
            (
                "/.env",
                "PORT=3000\nDB_PASS=made-up-word\n",
                Some((env, High)),
            ),
            (
                "/.env.local",
                "# mine\nPORT=3000\nHOST=db01\n",
                Some((env, Medium)),
            ),
            ("/.env.example", "PORT=3000\nDB_PASS=made-up-word\n", None),
            ("/.env", "PORT=3000\n", None),
            // SOPS encrypts each value, or those that it was told to.
            ("/.env", &of_sops(""), None),
            (
                "/.env",
                &of_sops("PORT=3000\nHOST=db01\n"),
                Some((env, Medium)),
            ),
            (
                "/.env",
                &of_sops("API_TOKEN=made-up-word\n"),
                Some((env, High)),
            ),
            ("/a?file=..%5Cweb.config", config, Some((web, High))),
            ("/a?q=web.config", config, None),
            (
                "/.npmrc",
                "//npm.example.com/:_authToken=made-up-word\n",
                Some(("Login of a package registry exposed", High)),
            ),
            (
                "/.npmrc",
                "//npm.example.com/:_authToken=${NPM_TOKEN}\nalways-auth=true\n",
                None,
            ),
            (
                "/.docker/config.json",
                r#"{"auths":{"r.example.com":{"auth":"YW5uOm1hZGUtdXA="}}}"#,
                Some(("Login of a Docker registry exposed", High)),
            ),
            (
                "/.docker/config.json",
                r#"{"auths":{"r.example.com":{"auth":""}},"credsStore":"desktop"}"#,
                None,
            ),
            (
                "/.kube/config",
                &with(kube, "made-up-word"),
                Some(("Login of a Kubernetes cluster exposed", High)),
            ),
            ("/.kube/config", "kind: Config\nusers: []\n", None),
            (
                "/.git-credentials",
                "https://ann:made-up-word@git.example.com\n",
                Some(("Login of a Git server exposed", High)),
            ),
            ("/.git-credentials", "https://git.example.com\n", None),
            (
                "/.netrc",
                "machine git.example.com\nlogin ann\npassword made-up-word\n",
                Some((".netrc file exposed", High)),
            ),
            ("/.netrc", "machine git.example.com login ann\n", None),
            (
                "/.my.cnf",
                "[client]\nuser=shop\npassword=made-up-word\n",
                Some(("Login of a database exposed", High)),
            ),
            (
                "/.pgpass",
                "db01:5432:shop:ann:made-up-word\n",
                Some(("Login of a database exposed", High)),
            ),
            ("/.my.cnf", "[client]\nuser=shop\n", None),
            (
                "/.aws/credentials",
                "[default]\naws_secret_access_key = made-up-word\n",
                Some(("AWS credentials file exposed", High)),
            ),
            ("/.aws/credentials", "[default]\nregion = eu-west-1\n", None),
            (
                "/.vscode/sftp.json",
                r#"{"host":"web01","password":"made-up-word"}"#,
                Some(("Login of the web server exposed", High)),
            ),
            (
                "/.vscode/sftp.json",
                r#"{"host":"web01","agent":"pageant"}"#,
                None,
            ),
            (
                "/conf/tomcat-users.xml",
                &user,
                Some(("tomcat-users.xml file exposed", High)),
            ),
            ("/conf/tomcat-users.xml", &commented, None),
            (
                "/terraform.tfstate",
                r#"{"version":4,"terraform_version":"1.9.0"}"#,
                Some(("Terraform state exposed", High)),
            ),
            ("/terraform.tfstate", r#"{"version":4}"#, None),
            (
                "/prod.tfvars",
                "region = \"eu\"\ndb_password = \"made-up-word\"\n",
                Some(("Terraform variables exposed", High)),
            ),
            ("/prod.tfvars", "region = \"eu\"\n", None),
            (
                "/group_vars/vault.yml",
                "$ANSIBLE_VAULT;1.1;AES256\n3132\n",
                Some(("Ansible vault exposed", Medium)),
            ),
            (
                "/group_vars/vault.yml",
                "How to use $ANSIBLE_VAULT;\n",
                None,
            ),
            (
                "/deploy/db.yaml",
                &with(secret, "bWFkZS11cA=="),
                Some(("Kubernetes secret exposed", High)),
            ),
            (
                "/deploy/db.yaml",
                &with(secret, "{{ .Values.password }}"),
                None,
            ),
            (
                "/deploy/app.yaml",
                &with(deployment, "made-up-word"),
                Some(("Kubernetes manifest with a password exposed", High)),
            ),
            (
                "/deploy/app.yaml",
                &with(deployment, "$(DB_PASSWORD)"),
                None,
            ),
            (
                "/docker-compose.prod.yml",
                &with(service, "made-up-word"),
                Some((compose, High)),
            ),
            (
                "/docker-compose.yml",
                &with(service, "${DB_PASSWORD:?set it}"),
                None,
            ),
            (
                "/config/database.yml",
                "production:\n  adapter: pg\n  password: made-up-word\n",
                Some(("database.yml file exposed", High)),
            ),
            (
                "/config/database.yml",
                "production:\n  password: <%= ENV['DB'] %>\n",
                None,
            ),
            (
                "/application.properties",
                "spring.datasource.password=made-up-word\n",
                Some((spring, High)),
            ),
            (
                "/a?name=application-prod.yml",
                "server:\n  port: 8080\n",
                Some((spring, Medium)),
            ),
            ("/application.yml", "openapi: 3.0.1\n", None),
            (
                "/appsettings.Production.json",
                r#"{"ConnectionStrings":{"Shop":"Host=db01"}}"#,
                Some(("appsettings.json file exposed", High)),
            ),
            (
                "/appsettings.json",
                r#"{"ApiUrl":"https://api.example.com"}"#,
                None,
            ),
            (
                "/.bash_history",
                "cd /srv/app\nmysql -u shop -pmade-up-word\n",
                Some(("History of a shell exposed", High)),
            ),
            ("/.bash_history", "The page is not here.\nGo back.\n", None),
            (
                "/~ann/.zsh_history",
                ": 1798538400:0;top\n",
                Some(("History of a shell exposed", High)),
            ),
            (
                "/.local/share/fish/fish_history",
                "- cmd: ls\n  when: 1798538400\n",
                Some(("History of a shell exposed", High)),
            ),
            (
                "/~ann/.viminfo",
                "# This viminfo file was generated by Vim 9.1.\n",
                Some(("History of an editor exposed", High)),
            ),
            (
                "/data/shop.script",
                "SET DATABASE UNIQUE NAME HSQLDB7E19\nCREATE USER SA PASSWORD DIGEST ''\n",
                Some(("Database dump exposed", High)),
            ),
            ("/data/film.script", "INT. SHOP. DAY\nANN: No.\n", None),
            // A table for a course, and one with people in it.
            (
                "/samples/atlas.sql",
                "CREATE TABLE land (name text);\nINSERT INTO land VALUES ('Chad');\n",
                None,
            ),
            (
                "/samples/shop.sql",
                "CREATE TABLE users (email text);\nINSERT INTO users VALUES ('a@example.com');\n",
                Some(("Database dump exposed", High)),
            ),
            (
                "/.idea/dataSources.xml",
                "<project><data-source name=\"shop@db01\"/></project>",
                Some(("Settings of an IDE exposed", Medium)),
            ),
            ("/.idea/dataSources.xml", "<project/>", None),
            (
                "/a?file=/WEB-INF/web.xml",
                "<?xml version=\"1.0\"?>\n<web-app/>",
                Some(("Folder WEB-INF exposed", High)),
            ),
            (
                "/WEB-INF/web.xml",
                "<?xml version=\"1.0\"?>\n<error/>",
                None,
            ),
            (
                "/files../etc/nginx/nginx.conf",
                "events {\n}\nhttp {\n}\n",
                Some(("Settings of nginx exposed", Medium)),
            ),
            ("/nginx.conf", "Where is it?\n", None),
            (
                "/a?file=/etc/apache2/apache2.conf",
                "ServerRoot \"/etc/apache2\"\n",
                Some(("Settings of Apache exposed", Medium)),
            ),
            ("/httpd.conf", "Where is it?\n", None),
            (
                "/php.ini",
                "; mine\nexpose_php = On\n",
                Some(("Settings of PHP exposed", Low)),
            ),
            ("/php.ini", "Where is it?\n", None),
            (
                "/.htaccess",
                "RewriteEngine On\n",
                Some((".htaccess file exposed", Low)),
            ),
            ("/.htaccess", "Where is it?\n", None),
            // The app.
            (
                "/shop.jar",
                "PK\u{3}\u{4}..BOOT-INF/classes/",
                Some(("Whole Java app exposed", High)),
            ),
            ("/shop.jar", "PK\u{3}\u{4}..META-INF/MANIFEST.MF", None),
            (
                "/data/shop.db",
                "SQLite format 3\0\u{10}",
                Some(("Database file exposed", High)),
            ),
            ("/data/shop.db", "SQLite format 2", None),
            (
                "/import/users.sql",
                "INSERT INTO users (id) VALUES (1);\n",
                Some(("Database dump exposed", High)),
            ),
            (
                "/import/users.sql",
                "ALTER TABLE users ADD mail text;\n",
                None,
            ),
            ("/.login.jsp.swo", "b0VIM 9.1\0", Some((copy, Medium))),
            ("/.login.jsp.swo", "no swap\0", None),
            (
                "/logs/error.log",
                "2026/12/29 10:23:29 [error] 35#0: *2 lua entry\n",
                Some((log, Medium)),
            ),
            (
                "/log/production.log",
                "Started GET \"/orders\" for 127.0.0.1\n",
                Some((log, Medium)),
            ),
            (
                "/npm-debug.log",
                "0 info it worked if it ends with ok\n",
                Some((log, Medium)),
            ),
            (
                "/error_log",
                "[29-Dec-2026 10:28:11 UTC] PHP Warning:  a\n",
                Some((log, Medium)),
            ),
            ("/changes.log", "1.2 Started on the new shop\n", None),
            // How it is built.
            (
                "/.gitlab-ci.yml",
                "stages:\n  - test\n",
                Some((DEPLOYMENT, Low)),
            ),
            (
                "/.github/workflows/ci.yml",
                "on: push\njobs:\n  a:\n",
                Some((DEPLOYMENT, Low)),
            ),
            (
                "/Dockerfile",
                "# mine\nFROM python:3.14\n",
                Some((DEPLOYMENT, Low)),
            ),
            ("/Jenkinsfile", "pipeline {\n}\n", Some((DEPLOYMENT, Low))),
            (
                "/main.tf",
                "provider \"aws\" {\n}\n",
                Some((DEPLOYMENT, Low)),
            ),
            (
                "/site.yml",
                "- name: all\n  hosts: all\n  roles:\n    - web\n",
                Some((DEPLOYMENT, Low)),
            ),
            (
                "/ecosystem.config.js",
                "module.exports = {\n  apps : [{\n",
                Some((DEPLOYMENT, Low)),
            ),
            ("/Dockerfile", "From here on, read the guide.\n", None),
            ("/news.yml", "- name: all\n  text: hosts\n", None),
            (
                "/package.json",
                r#"{"dependencies":{"express":"^4.18.2"}}"#,
                Some((PACKAGES, Low)),
            ),
            (
                "/package.json",
                r#"{"dependencies":{"vue":"^3.4.0"}}"#,
                None,
            ),
            (
                "/shop-ui@3.4.0/package.json",
                r#"{"dependencies":{"pg":"^8.11.0"}}"#,
                None,
            ),
            (
                "/composer.json",
                r#"{"require":{"php":"^8.2"}}"#,
                Some((PACKAGES, Low)),
            ),
            (
                "/Gemfile.lock",
                "GEM\n  remote: https://rubygems.org/\n",
                Some((PACKAGES, Low)),
            ),
            ("/yarn.lock", "# yarn lockfile v1\n", Some((PACKAGES, Low))),
            (
                "/requirements.txt",
                "Django==4.2.7\n",
                Some((PACKAGES, Low)),
            ),
            ("/requirements.txt", "A computer with a browser.\n", None),
            ("/build.gradle", "plugins {\n}\n", Some((PACKAGES, Low))),
        ] {
            let response = &[("content-type", "application/octet-stream")];
            let asked = |path, body| Asked {
                path,
                response,
                body,
                ..ASKED
            };
            check(asked(path, body.as_bytes()), expected);
            // A page that a server gives for any address names no such file.
            let page = format!("<html><body><pre>{body}</pre></body></html>");
            check(asked(path, page.as_bytes()), None);
        }
        // Compiled files, and what begins or is named as one does.
        let class = "Compiled Java code exposed";
        for (path, body, expected) in [
            (
                "/WEB-INF/classes/A.class",
                &b"\xCA\xFE\xBA\xBE\0\0\0\x46\0"[..],
                Some((class, Medium)),
            ),
            ("/A.class", b"\xCA\xFE\xBA\xBE\0\0\0\x02\x01", None),
            (
                "/bin/Shop.dll",
                b"MZ\x90\0\x03",
                Some(("Compiled .NET code exposed", Medium)),
            ),
            ("/_framework/Shop.dll", b"MZ\x90\0\x03", None),
            (
                "/files/1.zip",
                b"PK\x03\x04\x14\0\0\0\x08\09\x9c\x9d]\x07\xb2,rr\0\0\0z\0\0\0\x17\0\0\0www/config/database.php\xfb/",
                Some(("Archive of the app exposed", High)),
            ),
            (
                "/files/1.zip",
                b"PK\x03\x04\x14\0\0\0\x08\09\x9c\x9d]\x07\xb2,rr\0\0\0z\0\0\0\x0c\0\0\0img/lamp.png\x89",
                None,
            ),
            (
                "/public_html.tar.gz",
                b"\x1f\x8b\x08\0\0\0\0\0",
                Some(("Archive of the app exposed", Medium)),
            ),
            (
                "/shop-2026-12.sql.gz",
                b"\x1f\x8b\x08\0\0\0\0\0",
                Some(("Archive of the app exposed", Medium)),
            ),
            ("/downloads/shop-1.2.0.tar.gz", b"\x1f\x8b\x08\0\0\0\0\0", None),
            ("/backup.zip", b"<p>Not here", None),
            (
                "/data/shop.mdb",
                b"\0\x01\0\0Standard Jet DB\0",
                Some(("Database file exposed", High)),
            ),
            (
                "/__pycache__/a.cpython-314.pyc",
                b"\x2B\x0E\r\n\0",
                Some(("Compiled Python code exposed", Medium)),
            ),
            (
                "/images/Thumbs.db",
                b"\xD0\xCF\x11\xE0\xA1\xB1",
                Some(("Thumbs.db file exposed", Low)),
            ),
        ] {
            let response = &[("content-type", "application/octet-stream")];
            check(
                Asked {
                    path,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
    }

    // A release, a theme or a course is a ZIP too, and has a folder of settings.
    #[test]
    fn an_archive_is_told_from_a_download_by_the_names_in_it() {
        use Severity::{High, Medium};
        let title = "Archive of the app exposed";
        let response = &[("content-type", "application/octet-stream")];
        let zip = |names: &[&str]| {
            let mut all = Vec::new();
            for name in names {
                all.extend(b"PK\x03\x04\x14\0\0\0\x08\0\x39\x9c\x9d]\x07\xb2,rr\0\0\0z\0\0\0");
                all.extend((name.len() as u16).to_le_bytes());
                all.extend(b"\0\0");
                all.extend(name.as_bytes());
                all.extend([0x4b; 90]);
            }
            all
        };
        let tar = |names: &[&str]| {
            let mut all = Vec::new();
            for name in names {
                let mut head = [0; 1024];
                head[..name.len()].copy_from_slice(name.as_bytes());
                head[124..135].copy_from_slice(b"00000000012");
                head[257..262].copy_from_slice(b"ustar");
                all.extend(head);
            }
            all
        };
        let packed = |_: &[&str]| b"\x1f\x8b\x08\0\0\0\0\0".to_vec();
        type Pack<'a> = &'a dyn Fn(&[&str]) -> Vec<u8>;
        let (zip, tar, packed): (Pack, Pack, Pack) = (&zip, &tar, &packed);
        let nothing = [
            (
                "/releases/shop-kit-1.2.0.zip",
                zip,
                &["shop-kit/.env.example", "shop-kit/README.md"][..],
            ),
            (
                "/downloads/plugin-forms.zip",
                zip,
                &[
                    "plugin-forms/config/settings.php",
                    "plugin-forms/plugin.php",
                ],
            ),
            (
                "/downloads/laravel-starter.zip",
                zip,
                &[
                    "laravel-starter/config/app.php",
                    "laravel-starter/config/auth.php",
                ],
            ),
            (
                "/downloads/flask-tutorial.zip",
                zip,
                &["flaskr/settings.py", "flaskr/app.py"],
            ),
            (
                "/downloads/theme.zip",
                zip,
                &["theme/style.css", "theme/config/theme.yml"],
            ),
            (
                "/downloads/aspnet-sample.zip",
                zip,
                &["sample/appsettings.json", "sample/web.config"],
            ),
            (
                "/downloads/helm-chart.tar",
                tar,
                &["chart/Chart.yaml", "chart/config/values.yaml"],
            ),
            (
                "/downloads/cms-4.1.zip",
                zip,
                &["cms/configuration.php", "cms/install/schema.sql"],
            ),
            (
                "/kits/next-1.4.0.zip",
                zip,
                &["next-1.4.0/.env", "next-1.4.0/package.json"],
            ),
            (
                "/downloads/ssh2.zip",
                zip,
                &["ssh2/test/fixtures/id_rsa", "ssh2/lib/index.js"],
            ),
            (
                "/downloads/cms.zip",
                zip,
                &["wordpress/wp-config-sample.php", "wordpress/.gitignore"],
            ),
            ("/npm/backup/-/backup-1.0.3.tgz", packed, &[]),
            (
                "/download/website-builder-2.1.zip",
                zip,
                &["builder/index.js"],
            ),
            ("/files/database-design-course.zip", zip, &["course/1.pdf"]),
            ("/downloads/database-7.4.tar.gz", packed, &[]),
            ("/dump/-/dump-1.13.0.tgz", packed, &[]),
            (
                "/downloads/backup-buddy-1.2.zip",
                zip,
                &["buddy/readme.txt"],
            ),
            ("/downloads/website-templates.zip", zip, &["one/index.html"]),
            ("/samples/northwind.sql.gz", packed, &[]),
            (
                "/archive/refs/heads/main.zip",
                zip,
                &["shop-main/.env", "shop-main/README.md"],
            ),
            (
                "/downloads/com_shop.zip",
                zip,
                &["administrator/com_shop/configuration.php", "site/shop.php"],
            ),
            // A migration makes the tables, and nothing is in them.
            (
                "/downloads/supabase-starter.zip",
                zip,
                &[
                    "kit/package.json",
                    "kit/supabase/migrations/20260101120000_init.sql",
                ],
            ),
            (
                "/downloads/api-example.zip",
                zip,
                &["api/go.mod", "migrations/20240131120000_init.sql"],
            ),
            (
                "/downloads/spring-demo.zip",
                zip,
                &[
                    "demo/pom.xml",
                    "demo/src/main/resources/db/migration/V20260101__init.sql",
                ],
            ),
            // The tables of a module of Dolibarr.
            (
                "/files/module_shop-1.0.zip",
                zip,
                &[
                    "htdocs/shop/class/shop.class.php",
                    "htdocs/shop/sql/llx_shop.sql",
                ],
            ),
        ];
        for (path, pack, names) in nothing {
            let body = &pack(names);
            check(
                Asked {
                    path,
                    body,
                    response,
                    ..ASKED
                },
                None,
            );
        }
        for (path, pack, names, severity) in [
            ("/site.zip", zip, &["index.php", "wp-config.php"][..], High),
            // A starter kit has an `.env` too, and folders like those of a server.
            (
                "/files/1.zip",
                zip,
                &["shop/index.php", "shop/.env"],
                Medium,
            ),
            (
                "/files/1.tar",
                tar,
                &["a/index.js", "a/.env.production"],
                Medium,
            ),
            (
                "/files/1.zip",
                zip,
                &[
                    "kit/.env",
                    "kit/public/assets/vendor/bootstrap/css/bootstrap.min.css",
                    "kit/prisma/migrations/20260101000000_init/migration.sql",
                ],
                Medium,
            ),
            (
                "/files/1.tar",
                tar,
                &["a/.env", "a/vendor/autoload.php", "a/storage/logs/a.log"],
                Medium,
            ),
            // A day is no version.
            (
                "/shop-2026.12.29.zip",
                zip,
                &["shop/.env", "shop/node_modules/a/b.js"],
                Medium,
            ),
            ("/shop_29.12.2026.zip", zip, &["shop/.env"], Medium),
            ("/a.zip", zip, &["shop/.env", "shop/shop-dump.sql"], High),
            (
                "/a.zip",
                zip,
                &[
                    "shop/migrations/20260101_init.sql",
                    "shop/shop-2026-12-29.sql",
                ],
                High,
            ),
            ("/a.zip", zip, &["migration/wp-config.php"], High),
            ("/a.zip", zip, &["migration/shop-dump.sql"], High),
            ("/a.zip", zip, &["htdocs/shop/shop.sql"], High),
            (
                "/site.zip",
                zip,
                &["administrator/index.php", "configuration.php"],
                High,
            ),
            (
                "/a.zip",
                zip,
                &["config/database.yml", "config/master.key"],
                High,
            ),
            ("/a.zip", zip, &["app/etc/env.php", "index.php"], High),
            ("/a.zip", zip, &["sites/default/settings.php"], High),
            (
                "/a.zip",
                zip,
                &["Shop.dll", "web.config", "appsettings.Production.json"],
                High,
            ),
            // As cPanel, UpdraftPlus and Plesk call them.
            (
                "/backup-12.29.2026_03-10-00_shopuser.tar.gz",
                packed,
                &[],
                Medium,
            ),
            (
                "/wp-content/updraft/backup_2026-12-29-0310_My_Shop_1a2b3c4d5e6f-db.gz",
                packed,
                &[],
                Medium,
            ),
            (
                "/wp-content/updraft/backup_2026-12-29-0310_My_Shop_1a2b3c4d5e6f-others.zip",
                zip,
                &["index.php"],
                Medium,
            ),
            ("/backup_example.com_2612290310.tar.gz", packed, &[], Medium),
            ("/old.zip", zip, &["shop/.git/HEAD", "shop/index.php"], High),
            ("/a.zip", zip, &["public_html/includes/config.php"], High),
            (
                "/a.zip",
                zip,
                &["httpdocs/web.config", "httpdocs/default.aspx"],
                High,
            ),
            (
                "/a.tar",
                tar,
                &["htdocs/index.php", "htdocs/.htpasswd"],
                High,
            ),
            ("/a.zip", zip, &["keys/id_rsa"], High),
            ("/a.zip", zip, &["shop_2026-12-29.sql"], High),
            ("/a.zip", zip, &["var/shop-backup.sql"], High),
            ("/backup.zip", zip, &["a/index.html"], Medium),
            ("/backup-2026-12-29.tar.gz", packed, &[], Medium),
            ("/backup_20261229_0310.tgz", packed, &[], Medium),
            ("/www.tar.gz", packed, &[], Medium),
            ("/website_backup.zip", zip, &["a/index.html"], Medium),
            (
                "/db-dump.7z",
                &|_| b"7z\xBC\xAF\x27\x1C\0".to_vec(),
                &[],
                Medium,
            ),
            ("/database_full.tar.gz", packed, &[], Medium),
            ("/shop.sql.gz", packed, &[], Medium),
        ] {
            let body = &pack(names);
            check(
                Asked {
                    path,
                    body,
                    response,
                    ..ASKED
                },
                Some((title, severity)),
            );
        }
    }

    #[test]
    fn a_login_a_key_or_a_log_is_told_in_the_form_of_each_program() {
        use Severity::{High, Low, Medium};
        let login = "Login in a settings file exposed";
        let (settings, ssh) = ("Settings with a password exposed", "Folder .ssh exposed");
        let (hashes, log) = ("Password hash file exposed", "Log file exposed");
        let java = "Settings of a Java app exposed";
        let mapper =
            "<!DOCTYPE mapper PUBLIC \"-//mybatis.org//DTD Mapper 3.0//EN\" \"x\">\n<mapper/>";
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIG1hZGUtdXAtd29yZA ann@shop";
        let line = |form: &str| {
            let lines = [("30.123", "INFO"), ("31.456", "WARN"), ("32.789", "ERROR")];
            let lines = lines.map(|(at, it)| form.replace("AT", at).replace("INFO", it));
            lines.join("\n") + "\n"
        };
        for (path, body, expected) in [
            ("/redis.conf", "bind 0.0.0.0\nrequirepass made-up-word\n".to_string(), Some((login, High))),
            ("/redis.conf", "# requirepass foobared\nport 6379\n".into(), None),
            ("/.config/rclone/rclone.conf", "[shop]\ntype = sftp\npass = bm90LWEta2V5\n".into(), Some((login, High))),
            ("/etc/ipsec.secrets", ": PSK \"made-up-word\"\n".into(), Some((login, High))),
            ("/wpa_supplicant.conf", "network={\n    ssid=\"Shop\"\n    psk=\"made-up-word\"\n}\n".into(), Some((login, High))),
            ("/inventory.ini", "[web]\na.example.com ansible_ssh_pass=made-up-word\n".into(), Some((login, High))),
            ("/inventory.ini", "[web]\na.example.com ansible_ssh_pass=\"{{ vault_pass }}\"\n".into(), None),
            ("/WinSCP.ini", "[Sessions\\a]\nHostName=a.example.com\nPassword=A35C755E6D593D32\n".into(), Some((login, High))),
            ("/server.rdp", "full address:s:192.0.2.9\r\npassword 51:b:01000000D08C9DDF\r\n".into(), Some((login, High))),
            ("/server.rdp", "full address:s:192.0.2.9\r\nprompt for credentials:i:1\r\n".into(), None),
            ("/sitemanager.xml", "<?xml version=\"1.0\"?><FileZilla3><Pass encoding=\"base64\">bWFkZQ==</Pass></FileZilla3>".into(), Some((login, High))),
            ("/config/secrets.yml", "production:\n  secret_key_base: 6d6164652d75702d\n".into(), Some((settings, High))),
            ("/config/secrets.yml", "production:\n  secret_key_base: <%= ENV[\"SECRET_KEY_BASE\"] %>\n".into(), None),
            ("/group_vars/all.yml", "mysql_root_password: \"made-up-word\"\n".into(), Some((settings, High))),
            ("/group_vars/all.yml", "mysql_root_password: \"{{ vault_password }}\"\n".into(), None),
            ("/config/navigation.yml", "password: made-up-word\n".into(), None),
            ("/config/master.key", "0123456789abcdef".repeat(2), Some(("Key of a Rails app exposed", High))),
            ("/shop/config/master.key", "0123456789abcdef".repeat(2) + "\n", Some(("Key of a Rails app exposed", High))),
            ("/config/master.key", "0123456789abcdef".repeat(4), None),
            ("/config/master.key", "A key goes here.\n".into(), None),
            ("/files/master.key", "0123456789abcdef".repeat(2), None),
            ("/credentials.xml", "<?xml version='1.1'?>\n<com.cloudbees.plugins.credentials.SystemCredentialsProvider plugin=\"a\">".into(), Some(("Credentials of Jenkins exposed", High))),
            ("/credentials.xml", "<credentials><a/></credentials>".into(), None),
            ("/deploy.ppk", "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\n".into(), Some(("Private key of PuTTY exposed", High))),
            ("/deploy.ppk", "A key goes here.\n".into(), None),
            ("/.ssh/authorized_keys", format!("# deploy\n{key}\n"), Some((ssh, Medium))),
            ("/root/.ssh/known_hosts", format!("192.0.2.7 {key}\n"), Some((ssh, Medium))),
            ("/.ssh/config", "Host shop\n  HostName 192.0.2.7\n".into(), Some((ssh, Medium))),
            ("/ann.pub", format!("{key}\n"), None),
            ("/.htdigest", "ann:shop:0123456789abcdef0123456789abcdee\n".into(), Some((hashes, High))),
            ("/sums.txt", "a:b:0123456789abcdef0123456789abcdee\n".into(), None),
            ("/backup.ldif", "dn: uid=ann,dc=example,dc=com\nuserPassword:: e1NTSEF9bm90LWE=\n".into(), Some((hashes, High))),
            ("/backup.ldif", "dn: uid=ann,dc=example,dc=com\nmail: ann@example.com\n".into(), None),
            ("/crontab", "SHELL=/bin/sh\n*/5 * * * * www-data /srv/shop/cron.php\n".into(), Some((DEPLOYMENT, Low))),
            ("/crontab", "This page explains the five fields.\n".into(), None),
            ("/sql/pay.sql", "CREATE OR REPLACE FUNCTION pay(id int) RETURNS void AS $$\n".into(), Some(("Database schema exposed", Low))),
            ("/sql/pay.sql", "SELECT 1;\n".into(), None),
            // Told by what it says it is.
            ("/files?name=../classes/OrderMapper.xml", format!("<?xml version=\"1.0\"?>\n{mapper}"), Some((java, Medium))),
            ("/classes/Order.hbm.xml", "<!DOCTYPE hibernate-mapping PUBLIC \"-//Hibernate/Hibernate Mapping DTD 3.0//EN\" \"x\">\n<hibernate-mapping/>".into(), Some((java, Medium))),
            ("/struts.xml", "<?xml version=\"1.0\"?>\n<!DOCTYPE struts PUBLIC\n \"-//Apache Software Foundation//DTD Struts Configuration 2.5//EN\" \"x\">\n<struts/>".into(), Some((java, Medium))),
            ("/META-INF/persistence.xml", "<persistence xmlns=\"https://jakarta.ee/xml/ns/persistence\" version=\"3.0\">".into(), Some((java, Medium))),
            ("/applicationContext.xml", "<?xml version=\"1.0\"?>\n<beans xmlns=\"http://www.springframework.org/schema/beans\">".into(), Some((java, Medium))),
            ("/beans.xml", "<?xml version=\"1.0\"?>\n<beans><bean name=\"Arabica\"/></beans>".into(), None),
            ("/persistence.xml", "<persistence>Never give up.</persistence>".into(), None),
            // A log in each form.
            ("/logs/u_ex261228.log", "#Software: Microsoft Internet Information Services 10.0\r\n#Version: 1.0\r\n#Fields: date time c-ip\r\n".into(), Some((log, Medium))),
            ("/logs/app.log", line("2026-12-28 10:15:AT  INFO 4821 --- [nio-8080-exec-1] c.e.shop.Order : paid"), Some((log, Medium))),
            ("/app.log.1", line("2026-12-28 10:15:AT INFO [http-8080-1] com.example.Order - paid").replace('.', ","), Some((log, Medium))),
            ("/debug.log", line("2026-12-28T10:15:ATZ - shop.orders - INFO - paid"), Some((log, Medium))),
            ("/shop.log", line("{\"level\":\"INFO\",\"time\":\"2026-12-28T10:15:ATZ\",\"msg\":\"paid\"}"), Some((log, Medium))),
            ("/shop.log", line("INFO:shop.orders:paid"), None),
            ("/server.log", "[28/Dec/2026 10:15:30] \"GET /orders/7 HTTP/1.1\" 200 512\n".into(), Some((log, Medium))),
            ("/var/log/auth.log", "Dec 28 10:15:30 shop-1 sshd[4821]: Accepted publickey for deploy\n".into(), Some((log, Medium))),
            ("/runtime/logs/app.log", "2026-12-28 10:15:30 [192.0.2.7][-][-][error][yii\\db\\Exception] x\n".into(), Some((log, Medium))),
            ("/logs/catalina.out", "28-Dec-2026 10:15:30.123 INFO [main] org.apache.catalina.startup.Catalina.start x\n".into(), Some((log, Medium))),
            ("/ship.log", "2026-12-28 10:15:30 Lisbon to Porto\n".into(), None),
            ("/times.txt", line("2026-12-28 10:15:AT INFO at gate 7"), None),
        ] {
            let response = &[("content-type", "application/octet-stream")];
            let asked = |path, body| Asked { path, response, body, ..ASKED };
            check(asked(path, body.as_bytes()), expected);
            let page = format!("<html><body><pre>{body}</pre></body></html>");
            check(asked(path, page.as_bytes()), None);
        }
        let store = "Key store exposed";
        for (path, body, expected) in [
            (
                "/passwords.kdbx",
                &b"\x03\xD9\xA2\x9A\x67\xFB\x4B\xB5"[..],
                Some(("KeePass database exposed", Medium)),
            ),
            (
                "/shop.jks",
                b"\xFE\xED\xFE\xED\0\0\0\x02",
                Some((store, Medium)),
            ),
            (
                "/shop.p12",
                b"\x30\x82\x09\xC1\x02\x01\x03\x30",
                Some((store, Medium)),
            ),
            ("/shop.p12", b"\x30\x82\x09\xC1\x06\x09\x2A\x86", None),
            ("/passwords.kdbx", b"PK\x03\x04", None),
        ] {
            let response = &[("content-type", "application/octet-stream")];
            check(
                Asked {
                    path,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
    }

    #[test]
    fn an_endpoint_for_developers_is_told_by_how_its_answer_begins() {
        let (json, text) = (
            "application/json; charset=UTF-8",
            "text/plain; charset=utf-8",
        );
        let listed_as = |status: u16, path: &str, kind: &str, body: &str| {
            let found = listed(Asked {
                status,
                path,
                response: &[("content-type", kind)],
                body: body.as_bytes(),
                ..ASKED
            });
            found
                .into_iter()
                .map(|(title, _)| title)
                .collect::<Vec<_>>()
        };
        for (path, kind, body, title) in [
            ("/_debugbar/open?op=find", json, r#"[{"id":"X1","datetime":"2026-12-29 10:00:00","utime":1798538400.1,"method":"GET","uri":"\/","ip":"192.0.2.7"}]"#, "Laravel Debugbar store exposed"),
            ("/bar", json, r#"{"__meta":{"id":"X1","datetime":"2026-12-29 10:00:00","utime":1798538400.1,"method":"GET"},"php":{}}"#, "Laravel Debugbar store exposed"),
            ("/a.conf", "application/octet-stream", "#config-version=FGT60F-7.2.4-FW-build1396:opmode=0\nconfig system global\n", DEVICE),
            ("/a", text, "Building configuration...\n\nCurrent configuration : 6418 bytes\n!\nversion 12.2\n!\nhostname sw1\n!\n", DEVICE),
            ("/a.cfg", text, ": Saved\n:\nASA Version 9.8(2)\n!\nhostname fw1\n", DEVICE),
            ("/a.rsc", text, "# dec/29/2026 10:00:00 by RouterOS 6.49.7\n/interface bridge\n", DEVICE),
            ("/ns.conf", text, "#NS13.1 Build 42.47\nset ns config -IPAddress 192.0.2.2\n", DEVICE),
            ("/a.xml", "text/xml", "<?xml version=\"1.0\"?>\n<pfsense>\n<version>22.9</version>", DEVICE),
            ("/a.cfg", text, "!Software Version V200R005C00SPC500\n#\nsysname sw1\n", DEVICE),
            ("/a.conf", text, "## Last commit: 2026-12-29 10:00:00 UTC by ann\nversion 21.4R3.15;\nsystem {\n    host-name r1;\n", DEVICE),
            ("/a.scf", text, "#TMSH-VERSION: 15.1.2\n\ncli admin-partitions {\n", DEVICE),
            ("/a.txt", text, "set version 20.4R3\nset system host-name r1\n", DEVICE),
            ("/a.cfg", text, "; J9773A Configuration Editor; Created on release #YA.16.02.0012\nhostname \"sw1\"\n", DEVICE),
            ("/a.xml", "text/xml", "<?xml version=\"1.0\"?>\n<config version=\"10.1.0\" urldb=\"example\">\n", DEVICE),
            ("/config.boot", text, "firewall {\n    all-ping enable\n}\nsystem {\n    host-name gw1\n", DEVICE),
            ("/__clockwork/latest", json, r#"{"id":"1798538400-1234-5678","version":1,"type":"request","time":1798538400.1,"method":"GET"}"#, "Clockwork store exposed"),
            ("/json/version", json, "{\n  \"Browser\": \"node.js/v22.1.0\",\n  \"Protocol-Version\": \"1.1\"\n}", "Debugger exposed"),
            ("/json", json, r#"[{"id":"7","type":"page","webSocketDebuggerUrl":"ws://example.com:9222/devtools/page/7"}]"#, "Debugger exposed"),
            ("/debug/pprof/cmdline", text, "/srv/shopd\0-listen=:8080\0-dsn=shop:made-up-word@tcp(db:3306)/shop", "Command line of the server exposed"),
            ("/a", "application/octet-stream", "java\0-Xmx512m\0-jar\0/srv/shop.jar\0", "Command line of the server exposed"),
            ("/manage/dump", text, "2026-12-29 10:00:00\nFull thread dump OpenJDK 64-Bit Server VM (21.0.1+12 mixed mode):\n\n\"main\" #1 prio=5\n", "Java thread dump exposed"),
            ("/debug/pprof/goroutine?debug=1", text, "goroutine profile: total 12\n3 @ 0x43e2ce\n", "Go profile exposed"),
            ("/debug/pprof/heap?debug=1", text, "heap profile: 5: 9680 [54: 1234] @ heap/1048576\n", "Go profile exposed"),
            ("/env", json, r#"{"HOSTNAME":"web-1","DB_PASS":"made-up-word","PATH":"/usr/local/bin:/usr/bin"}"#, "Environment of a process exposed"),
            ("/debug/env", text, "HOSTNAME=web-1\nDB_PASS=made-up-word\nPATH=/usr/local/bin:/usr/bin\nHOME=/root\n", "Environment of a process exposed"),
        ] {
            assert_eq!(listed_as(200, path, kind, body), [title], "{path} {body}");
            assert_eq!(listed_as(404, path, kind, body), [""; 0], "404 {path}");
            // A manual has the same in a sample.
            let page = format!("<h1>How to</h1><pre>{}</pre>", body.replace('<', "&lt;"));
            assert_eq!(listed_as(200, path, "text/html", &page), [""; 0], "{page}");
        }
        for (kind, body) in [
            (
                json,
                r#"[{"id":"X1","datetime":"2026-12-29 10:00:00","title":"Concert"}]"#,
            ),
            (
                json,
                r#"{"id":"17-1","version":1,"type":"invoice","time":17}"#,
            ),
            (json, r#"{"Browser":"Firefox","visits":7}"#),
            (json, r#"{"url":"wss://example.com/live"}"#),
            (json, r#"{"PATH":"/shop/lamps","HOME":"/"}"#),
            (
                json,
                r#"{"remoteEnv":{"PATH":"${containerEnv:PATH}:/srv/bin","HOME":"/root"}}"#,
            ),
            (text, "s\0h\0o\0p\0 \0-\0a\0"),
            (text, "Ann\0Bob\0"),
            (text, "A full thread dump helps here.\n"),
            (text, "pool: the big one\nlane: 4\n"),
            (text, "PATH=/usr/bin\n"),
            (text, "To name the switch, write:\n\nhostname sw1\n"),
        ] {
            assert_eq!(listed_as(200, "/a", kind, body), [""; 0], "{body}");
        }
        for body in [
            "/srv/shopd\0-dsn=shop:made-up-word@tcp(db)/shop",
            "DB_PASS=made-up-word\nHOME=/root\nPATH=/usr/bin\n",
        ] {
            let found = scanned(Asked {
                response: &[("content-type", text)],
                body: body.as_bytes(),
                ..ASKED
            });
            let shown = &found[0].evidence;
            assert!(!shown.is_empty() && !shown.contains("made-up"), "{shown}");
        }
    }

    #[test]
    fn a_source_map_counts_when_it_has_the_code_of_the_app() {
        let map = |sources: Value, content: Option<Value>| {
            let mut map = json!({ "version": 3, "sources": sources, "mappings": "AAAA" });
            if let Some(content) = content {
                map["sourcesContent"] = content;
            }
            map.to_string()
        };
        let own = json!([
            "webpack://app/node_modules/a/index.js",
            "webpack://app/src/pay.ts"
        ]);
        let styles = json!(["src/site.scss"]);
        let library = json!([
            "webpack://app/node_modules/a/index.js",
            "webpack://app/webpack/runtime"
        ]);
        let code = json!(["a", "b"]);
        let found = Some(("Source map with the original source", Severity::Low));
        for (path, body, expected) in [
            (
                "/app.js.map",
                map(own.clone(), Some(code.clone())),
                found.clone(),
            ),
            (
                "/_next/app.js.map",
                map(own.clone(), Some(code.clone())).replace(",", ", "),
                found,
            ),
            ("/app.js.map", map(library, Some(code.clone())), None),
            ("/site.css.map", map(styles, Some(json!(["a"]))), None),
            ("/app.js.map", map(own, None), None),
            (
                "/api/feeds",
                json!({ "sources": ["a", "b"], "items": code }).to_string(),
                None,
            ),
        ] {
            let response = &[("content-type", "application/json")];
            check(
                Asked {
                    path,
                    response,
                    body: body.as_bytes(),
                    ..ASKED
                },
                expected,
            );
        }
    }

    #[test]
    fn graphql_that_corrects_a_name_is_found() {
        let answer = |message: &str| json!({ "errors": [{ "message": message }] }).to_string();
        let found = Some(("GraphQL suggests the names of fields", Severity::Info));
        for (body, expected) in [
            (
                answer("Cannot query field \"usr\" on type \"Query\". Did you mean \"user\"?"),
                found.clone(),
            ),
            (
                answer("Unknown argument \"i\" on field \"Query.user\". Did you mean \"id\"?"),
                found,
            ),
            (
                answer("Cannot query field \"usr\" on type \"Query\"."),
                None,
            ),
            (
                json!({ "results": [], "hint": "Did you mean \"shoes\"?" }).to_string(),
                None,
            ),
            (answer("Unknown city. Did you mean Paris"), None),
        ] {
            let response = &[("content-type", "application/json")];
            for status in [200, 400] {
                let asked = Asked {
                    path: "/graphql",
                    status,
                    response,
                    body: body.as_bytes(),
                    ..ASKED
                };
                check(asked, expected.clone());
            }
        }
    }

    #[test]
    fn storage_that_anyone_reads_or_writes_is_found() {
        let grant = |who: &str, may: &str| {
            format!(
                "<AccessControlPolicy><Grant><Grantee><URI>http://acs.example.com/groups/global/{who}</URI></Grantee><Permission>{may}</Permission></Grant></AccessControlPolicy>"
            )
        };
        let db = "app.firebaseio.com";
        let read = Some(("Firebase database lets anyone read", Severity::Medium));
        let write = Some(("Firebase database lets anyone write", Severity::High));
        let bucket = Some(("Storage bucket lets anyone write", Severity::High));
        let signed: &[(&str, &str)] = &[("authorization", "Bearer x")];
        for (method, host, path, status, request, body, expected) in [
            (
                "GET",
                db,
                "/.json",
                200,
                &[][..],
                "{\"users\":{}}".to_string(),
                read,
            ),
            ("PUT", db, "/a.json", 200, &[], "{\"a\":1}".into(), write),
            (
                "GET",
                "files.example.com",
                "/?acl",
                200,
                &[],
                grant("AllUsers", "FULL_CONTROL"),
                bucket,
            ),
            // Closed, empty, asked for with a sign-in, and data of another host.
            (
                "GET",
                db,
                "/.json",
                401,
                &[],
                "{\"error\":\"Permission denied\"}".into(),
                None,
            ),
            ("GET", db, "/.json", 200, &[], "null".into(), None),
            ("GET", db, "/a.json", 200, signed, "{\"a\":1}".into(), None),
            (
                "GET",
                db,
                "/a.json?auth=x",
                200,
                &[],
                "{\"a\":1}".into(),
                None,
            ),
            (
                "GET",
                "shop.example.com",
                "/a.json",
                200,
                &[],
                "{\"a\":1}".into(),
                None,
            ),
            (
                "GET",
                "files.example.com",
                "/?acl",
                200,
                &[],
                grant("AllUsers", "READ"),
                None,
            ),
            (
                "GET",
                "files.example.com",
                "/?acl",
                200,
                &[],
                grant("LogDelivery", "WRITE"),
                None,
            ),
        ] {
            let response = &[(
                "content-type",
                if body.starts_with('<') {
                    "application/xml"
                } else {
                    "application/json"
                },
            )];
            let body = body.as_bytes();
            check(
                Asked {
                    method,
                    host,
                    path,
                    status,
                    request,
                    response,
                    body,
                },
                expected,
            );
        }
    }

    #[test]
    fn a_host_that_a_service_does_not_know_is_found() {
        let s3 = "<Error><Code>NoSuchBucket</Code><BucketName>a</BucketName></Error>";
        let xml: &[(&str, &str)] = &[
            ("content-type", "application/xml"),
            ("x-amz-request-id", "A1"),
        ];
        let other: &[(&str, &str)] = &[("content-type", "application/xml")];
        let page: &[(&str, &str)] = &[("content-type", "text/html")];
        let pages = "<p><strong>There isn't a GitHub Pages site here.</strong></p>";
        let heroku = "<iframe src=\"//www.herokucdn.com/error-pages/no-such-app.html\"></iframe>";
        let found = Some((
            "Host leads to a service where nobody has it",
            Severity::Medium,
        ));
        for (host, status, response, body, expected) in [
            ("files.example.com", 404, xml, s3, found.clone()),
            ("docs.example.com", 404, page, pages, found.clone()),
            ("app.example.com", 404, page, heroku, found),
            // A key that is missing in a bucket that is there, a store that
            // only speaks like S3, the service itself, and a page about it.
            (
                "files.example.com",
                404,
                xml,
                "<Error><Code>NoSuchKey</Code></Error>",
                None,
            ),
            ("files.example.com", 404, other, s3, None),
            ("someone.github.io", 404, page, pages, None),
            ("docs.example.com", 200, page, pages, None),
            (
                "docs.example.com",
                404,
                page,
                "<p>There is no GitHub Pages site for you.</p>",
                None,
            ),
        ] {
            let body = body.as_bytes();
            check(
                Asked {
                    host,
                    status,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
    }

    #[test]
    fn an_answer_about_a_person_counts_where_another_could_get_it() {
        const SIGNED: &[(&str, &str)] = &[("cookie", "session=Ab19Cd28Ef37Gh46")];
        const JSON: (&str, &str) = ("content-type", "application/json");
        let hit: &[(&str, &str)] = &[JSON, ("x-cache", "HIT from edge")];
        let aged: &[(&str, &str)] = &[JSON, ("age", "31")];
        let session: &[(&str, &str)] = &[
            ("cf-cache-status", "HIT"),
            (
                "set-cookie",
                "session=Zk29pLm7QwXc81Vb; Path=/; Secure; HttpOnly; SameSite=Lax",
            ),
        ];
        let miss: &[(&str, &str)] = &[JSON, ("x-cache", "MISS from edge"), ("age", "0")];
        let own = json!({ "user": { "email": "alice@corp.test" } }).to_string();
        let phone = json!([{ "mobileNumber": "010-0000-0000" }]).to_string();
        let masked =
            json!({ "email": "a****@corp.test", "phoneNumber": "010-****-0000" }).to_string();
        let shop = json!({ "supportEmail": "help@corp.test", "phone": "02-000-0000" }).to_string();
        let cache = || Some((SHARED_CACHE, Severity::Medium));
        let counted = || Some((COUNTED, Severity::Info));
        for (path, request, response, body, expected) in [
            ("/api/me", SIGNED, hit, own.as_str(), cache()),
            ("/api/me", SIGNED, aged, &phone, cache()),
            ("/", SIGNED, session, "", cache()),
            ("/api/users/42", SIGNED, miss, &own, counted()),
            ("/api/users/42/orders", SIGNED, miss, &phone, counted()),
            // Fresh from the server, nobody signed in, nothing of a person, a
            // number that is a day, and an ID that nobody counts up.
            ("/api/me", SIGNED, miss, &own, None),
            ("/api/me", &[], hit, &own, None),
            ("/api/shops", SIGNED, hit, &shop, None),
            ("/api/users/42", SIGNED, miss, &masked, None),
            ("/api/users/42", &[], miss, &own, None),
            ("/api/log/20261224", SIGNED, miss, &own, None),
            (
                "/api/users/6f1d2c3b-0a4e-4f5b-9c8d-7e6f5a4b3c2d",
                SIGNED,
                miss,
                &own,
                None,
            ),
            (
                "/",
                SIGNED,
                &[
                    ("cf-cache-status", "HIT"),
                    ("set-cookie", "theme=dark; Path=/"),
                ],
                "",
                None,
            ),
        ] {
            let body = body.as_bytes();
            check(
                Asked {
                    path,
                    request,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
    }

    #[test]
    fn a_script_with_an_answer_about_a_person_can_be_loaded_by_another_site() {
        const SIGNED: &[(&str, &str)] = &[("cookie", "session=Ab19Cd28Ef37Gh46")];
        let person = r#"{"id":7,"email":"alice@corp.test"}"#;
        let script = "application/javascript; charset=utf-8";
        let call = format!("onSession({person});");
        let guarded = format!("/**/ typeof onSession === 'function' && onSession({person});\n");
        let found = || Some((AS_A_SCRIPT, Severity::Medium));
        for (path, request, kind, body, expected) in [
            (
                "/session.js?callback=onSession",
                SIGNED,
                script,
                call.as_str(),
                found(),
            ),
            (
                "/session?v=2&cb=onSession",
                SIGNED,
                "text/javascript",
                &guarded,
                found(),
            ),
            // The site's own name, nobody signed in, no person, and an answer
            // that no page can load as a script.
            ("/session.js?v=2", SIGNED, script, &call, None),
            ("/session.js?callback=onSession", &[], script, &call, None),
            (
                "/session.js?callback=onSession",
                SIGNED,
                script,
                "onSession(null);",
                None,
            ),
            (
                "/session.js?callback=onSession",
                SIGNED,
                script,
                r#"onSession({"items":["a@b"]});"#,
                None,
            ),
            (
                "/session.js?callback=onSession",
                SIGNED,
                "application/json",
                &call,
                None,
            ),
        ] {
            check(
                Asked {
                    path,
                    request,
                    response: &[("content-type", kind)],
                    body: body.as_bytes(),
                    ..ASKED
                },
                expected,
            );
        }
    }

    // Each such answer was read as JSON once for this rule alone, which took a
    // third of what its capture cost.
    #[test]
    fn an_answer_is_read_as_json_once_and_only_if_it_may_be_personal() {
        for (body, read, found) in [
            (r#"{"items":[{"id":1,"name":"a"}]}"#, 0, false),
            (r#"{"user":{"email":"alice@corp.test"}}"#, 1, true),
            (r#"{"user":{"e\u006dail":"alice\u0040corp.test"}}"#, 1, true),
            (r#"{"Mobile_No":"010-0000-0000"}"#, 1, true),
            (r#"{"cellPhone":"010-0000-0000"}"#, 1, true),
            (r#"{"DATE-OF-BIRTH":"1990-01-01"}"#, 1, true),
            (r#"{"d.o.b":"1990-01-01"}"#, 1, true),
        ] {
            let before = crate::scanner::ANSWERS_READ.get();
            check(
                Asked {
                    path: "/api/users/42",
                    request: &[("cookie", "session=Ab19Cd28Ef37Gh46")],
                    response: &[("content-type", "application/json")],
                    body: body.as_bytes(),
                    ..ASKED
                },
                found.then_some((COUNTED, Severity::Info)),
            );
            let now = crate::scanner::ANSWERS_READ.get();
            assert_eq!(now - before, read, "{body}");
        }
    }
}
