//! The scripts of Replace: JavaScript of the person that changes a request or
//! an answer, run by QuickJS. A script sees no file, no network and no timer.
//!
//! A runtime does not go from thread to thread, so each script that is on has
//! one of its own, made at its first message. What the script keeps in its
//! variables stays there for the next one. It ends once nobody holds the
//! `Script` any more: its rule was saved anew, or its session is gone.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

use aes::{
    cipher::{Block, BlockCipher, BlockDecrypt, BlockEncrypt, BlockSizeUser, KeyInit},
    Aes128, Aes192, Aes256,
};
use aes_gcm::{
    aead::{
        consts::{U12, U16},
        generic_array::GenericArray,
        Aead,
    },
    AesGcm,
};
use base64::{
    alphabet,
    engine::{
        general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD, URL_SAFE_NO_PAD},
        DecodePaddingMode,
    },
    Engine as _,
};
use bytes::Bytes;
use md5::{digest::core_api::BlockSizeUser as HashBlock, Digest, Md5};
use rquickjs::{
    context::EvalOptions, Array, CatchResultExt, CaughtError, Context, Ctx, Exception, Function,
    IntoJs, Object, Runtime, TypedArray, Value,
};
use rsa::sha2::{Sha256, Sha512};
use sha1::Sha1;
use tokio::sync::{oneshot, OnceCell};

use crate::model::HeaderRecord;

/// How long one call may take, and the code outside the functions.
const CALL: Duration = Duration::from_secs(1);
/// How long a message may wait for those before it.
const WAIT: Duration = Duration::from_secs(5);
/// The engine looks at its clock between two steps of the code. A step that
/// never ends, such as a search through an endless object, goes past that.
const NEVER_ENDS: Duration = Duration::from_secs(WAIT.as_secs() + 2 * CALL.as_secs() + 3);
const MEMORY: usize = 64 << 20;
const STACK: usize = 512 << 10;
/// The longest body that a script is given.
pub(crate) const MAX_BODY: usize = 16 << 20;
/// What `console.log` keeps of one call.
const MAX_OUTPUT: usize = 16 << 10;

const TOO_SLOW: &str = "it took longer than 1 s";
const STUCK: &str = "it does not end, so it runs no more until it is saved again";

/// A request as a script gets it. A body is the reason why there is none where
/// the script cannot read it.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub method: String,
    pub path: String,
    pub headers: Vec<HeaderRecord>,
    pub body: Result<Bytes, &'static str>,
}

#[derive(Clone, Debug)]
pub(crate) struct Response {
    pub status: u16,
    pub headers: Vec<HeaderRecord>,
    pub body: Result<Bytes, &'static str>,
}

/// What a function made of its message. A body that it left alone is not there.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Message {
    pub method: String,
    pub path: String,
    pub status: u16,
    pub headers: Vec<HeaderRecord>,
    /// Where each header stood in the message that came: none if it is new.
    pub places: Vec<Option<usize>>,
    pub body: Option<Bytes>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Done {
    Goes(Message),
    /// Sniper answers a request with this, and sends nothing.
    Reply(Message),
    Drop,
}

/// What came of one call: an error has the line in the person's code.
#[derive(Debug)]
pub(crate) struct Ran {
    pub done: Result<Done, String>,
    /// What the script wrote with `console.log`.
    pub output: String,
}

impl Ran {
    fn failed(why: impl Into<String>) -> Self {
        Self {
            done: Err(why.into()),
            output: String::new(),
        }
    }
}

struct Job {
    request: Request,
    response: Option<Response>,
    came: Instant,
    ran: oneshot::Sender<Ran>,
}

/// The thread of a script, once its code has run.
pub(crate) struct Engine {
    jobs: mpsc::Sender<Job>,
    pub on_request: bool,
    pub on_response: bool,
}

#[derive(Default)]
struct Slot {
    engine: OnceCell<Result<Engine, String>>,
    is_stuck: AtomicBool,
}

/// Holds the thread of one script. Its clones are of the same.
#[derive(Clone, Default)]
pub struct Script(Arc<Slot>);

impl std::fmt::Debug for Script {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Script")
    }
}

impl Script {
    /// The thread, which runs `code` first if it is not there yet. An error is
    /// what is wrong with the code.
    pub(crate) async fn engine(&self, code: &str) -> Result<&Engine, &str> {
        let start = async {
            let (jobs, todo) = mpsc::channel();
            let (loaded, is_loaded) = oneshot::channel();
            let code = code.to_string();
            std::thread::Builder::new()
                .name("replace-script".into())
                .spawn(move || serve(&code, loaded, &todo))
                .map_err(|error| format!("no thread for it: {error}"))?;
            let (on_request, on_response) = tokio::time::timeout(NEVER_ENDS, is_loaded)
                .await
                .map_err(|_| STUCK)?
                .map_err(|_| "it ended by itself")??;
            Ok(Engine {
                jobs,
                on_request,
                on_response,
            })
        };
        let engine = self.0.engine.get_or_init(|| start).await;
        engine.as_ref().map_err(String::as_str)
    }

    /// Runs `onResponse` where there is a response, or else `onRequest`. None
    /// where the script has no such function. Messages come to it one by one.
    pub(crate) async fn run(
        &self,
        code: &str,
        request: Request,
        response: Option<Response>,
    ) -> Option<Ran> {
        let engine = match self.engine(code).await {
            Ok(engine) => engine,
            // The answer needs no second word for it.
            Err(_) if response.is_some() => return None,
            Err(why) => return Some(Ran::failed(why)),
        };
        let has = match response {
            Some(_) => engine.on_response,
            None => engine.on_request,
        };
        if !has {
            return None;
        }
        if self.0.is_stuck.load(Ordering::Relaxed) {
            return Some(Ran::failed(STUCK));
        }
        let (ran, came) = oneshot::channel();
        let job = Job {
            request,
            response,
            came: Instant::now(),
            ran,
        };
        if engine.jobs.send(job).is_err() {
            return Some(Ran::failed("it ended by itself"));
        }
        Some(match tokio::time::timeout(NEVER_ENDS, came).await {
            Ok(Ok(ran)) => ran,
            Ok(Err(_)) => Ran::failed("it ended by itself"),
            Err(_) => {
                self.0.is_stuck.store(true, Ordering::Relaxed);
                Ran::failed(STUCK)
            }
        })
    }
}

/// What the helpers of one thread share.
#[derive(Default)]
struct Shared {
    /// The call that runs, and the bodies of its request and its response. One
    /// that the script kept of an earlier message reads nothing of this one.
    call: Cell<u32>,
    bodies: RefCell<[Bytes; 2]>,
    output: RefCell<String>,
}

fn serve(
    code: &str,
    loaded: oneshot::Sender<Result<(bool, bool), String>>,
    jobs: &mpsc::Receiver<Job>,
) {
    let until = Rc::new(Cell::new(Instant::now() + CALL));
    let engine = Runtime::new().and_then(|runtime| {
        runtime.set_memory_limit(MEMORY);
        runtime.set_max_stack_size(STACK);
        let until = Rc::clone(&until);
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > until.get())));
        Ok((Context::full(&runtime)?, runtime))
    });
    let (context, _runtime) = match engine {
        Ok(engine) => engine,
        Err(error) => {
            let _ = loaded.send(Err(error.to_string()));
            return;
        }
    };
    context.with(|cx| {
        let shared = Rc::new(Shared::default());
        let (call, on_request, on_response) = match load(&cx, code, &shared) {
            Ok(functions) => functions,
            Err(why) => {
                let _ = loaded.send(Err(why));
                return;
            }
        };
        if loaded
            .send(Ok((on_request.is_some(), on_response.is_some())))
            .is_err()
        {
            return;
        }
        while let Ok(job) = jobs.recv() {
            // Nobody waits for it any more.
            if job.ran.is_closed() {
                continue;
            }
            if job.came.elapsed() > WAIT {
                let why = "it waited longer than 5 s for the messages before it";
                let _ = job.ran.send(Ran::failed(why));
                continue;
            }
            let run = match job.response {
                Some(_) => &on_response,
                None => &on_request,
            };
            let Some(run) = run else { continue };
            until.set(Instant::now() + CALL);
            let done = answer(&cx, &shared, &call, run, job.request, job.response);
            shared.bodies.take();
            let output = shared.output.take();
            let _ = job.ran.send(Ran { done, output });
        }
    });
}

type Functions<'js> = (Function<'js>, Option<Function<'js>>, Option<Function<'js>>);

/// Runs the prelude and then the code of the person.
fn load<'js>(cx: &Ctx<'js>, code: &str, shared: &Rc<Shared>) -> Result<Functions<'js>, String> {
    let as_file = |name: &str, code: &str| {
        let mut options = EvalOptions::default();
        options.strict = false;
        options.filename = Some(name.into());
        cx.eval_with_options::<Value, _>(code, options)
    };
    let call = (|| {
        let native = native(cx, shared)?;
        let prelude = as_file("prelude", include_str!("script/prelude.js"))?;
        prelude.get::<Function>()?.call::<_, Function>((native,))
    })();
    let call = call.catch(cx).map_err(|error| why(&error))?;
    as_file(FILE, code).catch(cx).map_err(|error| why(&error))?;
    // By its name, for it can be a `const` too, which is no property of anything.
    let named = |name: &str| {
        let code = format!("typeof {name} === 'function' ? {name} : undefined");
        as_file("prelude", &code).and_then(|it| it.get::<Option<Function>>())
    };
    let named = |name| named(name).catch(cx).map_err(|error| why(&error));
    let (on_request, on_response) = (named("onRequest")?, named("onResponse")?);
    if on_request.is_none() && on_response.is_none() {
        return Err("it has no function onRequest and none onResponse".into());
    }
    Ok((call, on_request, on_response))
}

/// The name of the person's code in a trace.
const FILE: &str = "script";

/// What a script threw, with the line in the person's code.
fn why(error: &CaughtError) -> String {
    let (line, said) = match error {
        CaughtError::Exception(error) => {
            let message = error.message().unwrap_or_default();
            if message == "interrupted" {
                return TOO_SLOW.into();
            }
            let trace = error.stack().unwrap_or_default();
            let line = trace.split_once(&format!("{FILE}:")).map(|(_, rest)| {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                rest[..digits].to_string()
            });
            let name = error.as_object().get::<_, String>("name");
            (
                line,
                format!("{}: {message}", name.as_deref().unwrap_or("Error")),
            )
        }
        // An engine without memory can make no error to throw.
        CaughtError::Error(rquickjs::Error::Exception) => (None, "out of memory".into()),
        CaughtError::Value(value) if value.is_null() => (None, "out of memory".into()),
        CaughtError::Value(value) => {
            let text = value.as_string().and_then(|text| text.to_string().ok());
            (None, text.unwrap_or_else(|| "it threw no error".into()))
        }
        CaughtError::Error(error) => (None, error.to_string()),
    };
    match line.filter(|line| !line.is_empty()) {
        Some(line) => format!("line {line}: {said}"),
        None => said,
    }
}

fn answer<'js>(
    cx: &Ctx<'js>,
    shared: &Shared,
    call: &Function<'js>,
    run: &Function<'js>,
    request: Request,
    response: Option<Response>,
) -> Result<Done, String> {
    shared.call.set(shared.call.get().wrapping_add(1));
    let given = |which: usize, headers: Vec<HeaderRecord>, body: Result<Bytes, &'static str>| {
        let it = Object::new(cx.clone())?;
        let (names, values): (Vec<_>, Vec<_>) =
            headers.into_iter().map(|it| (it.name, it.value)).unzip();
        it.set("names", names)?;
        it.set("values", values)?;
        it.set("call", shared.call.get())?;
        match body {
            Ok(body) if body.len() > MAX_BODY => it.set("lacks", "the body is over 16 MB")?,
            Ok(body) => shared.bodies.borrow_mut()[which] = body,
            Err(why) => it.set("lacks", why)?,
        }
        rquickjs::Result::Ok(it)
    };
    let gave = (|| {
        let asked = given(0, request.headers, request.body)?;
        let (fields, fixed) = (Object::new(cx.clone())?, Object::new(cx.clone())?);
        fields.set("method", request.method)?;
        fields.set("path", request.path)?;
        fixed.set("scheme", request.scheme)?;
        fixed.set("host", request.host)?;
        fixed.set("port", request.port)?;
        asked.set("fields", fields)?;
        asked.set("fixed", fixed)?;
        let Some(response) = response else {
            return call.call::<_, Object>((run.clone(), asked));
        };
        let came = given(1, response.headers, response.body)?;
        let fields = Object::new(cx.clone())?;
        fields.set("status", response.status)?;
        came.set("fields", fields)?;
        came.set("fixed", Object::new(cx.clone())?)?;
        call.call((run.clone(), asked, came))
    })();
    let done = gave.and_then(|gave| {
        let kind: Option<String> = gave.get("answer")?;
        if kind.as_deref() == Some("drop") {
            return Ok(Done::Drop);
        }
        let (names, values): (Vec<String>, Vec<String>) = (gave.get("names")?, gave.get("values")?);
        let headers = names.into_iter().zip(values);
        let body: Option<Value> = gave.get("body")?;
        let body = match body {
            None => None,
            Some(body) => Some(match body.as_string() {
                Some(text) => Bytes::from(text.to_string()?),
                None => Bytes::copy_from_slice(slice(&body.get()?)),
            }),
        };
        let message = Message {
            method: gave.get::<_, Option<String>>("method")?.unwrap_or_default(),
            path: gave.get::<_, Option<String>>("path")?.unwrap_or_default(),
            status: gave.get::<_, Option<u16>>("status")?.unwrap_or_default(),
            headers: headers
                .map(|(name, value)| HeaderRecord { name, value })
                .collect(),
            places: (gave.get::<_, Vec<i32>>("places")?.into_iter())
                .map(|place| usize::try_from(place).ok())
                .collect(),
            body,
        };
        Ok(match kind {
            Some(_) => Done::Reply(message),
            None => Done::Goes(message),
        })
    });
    done.catch(cx).map_err(|error| why(&error))
}

/// The bytes of an array. An empty one has no place in memory.
fn slice<'a>(bytes: &'a TypedArray<'_, u8>) -> &'a [u8] {
    bytes.as_bytes().unwrap_or_default()
}

/// Bytes for the script, in memory that counts against its limit.
struct Out(Vec<u8>);

impl<'js> IntoJs<'js> for Out {
    fn into_js(self, cx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        Ok(TypedArray::new_copy(cx.clone(), self.0)?.into_value())
    }
}

type Given<'js> = TypedArray<'js, u8>;

/// What the prelude has from Sniper. All of it is a function of what it is given.
fn native<'js>(cx: &Ctx<'js>, shared: &Rc<Shared>) -> rquickjs::Result<Object<'js>> {
    let it = Object::new(cx.clone())?;
    let set = |name: &str, function: rquickjs::Result<Function<'js>>| it.set(name, function?);
    let new = cx.clone();
    let of = Rc::clone(shared);
    let came = move |cx: Ctx<'js>, call: u32, is_response: bool, as_text: bool| {
        if call != of.call.get() {
            let why = "This message is gone: read its body while the function runs";
            return Err(Exception::throw_type(&cx, why));
        }
        let body = of.bodies.borrow()[usize::from(is_response)].clone();
        if as_text {
            return String::from_utf8_lossy(&body).into_js(&cx);
        }
        Ok(TypedArray::new_copy(cx, body)?.into_value())
    };
    set("came", Function::new(new.clone(), came))?;
    let of = Rc::clone(shared);
    let log = move |line: String| {
        let mut output = of.output.borrow_mut();
        if output.len() < MAX_OUTPUT {
            if !output.is_empty() {
                output.push('\n');
            }
            let left = MAX_OUTPUT.saturating_sub(output.len());
            output.push_str(cut(&line, left));
        }
    };
    set("log", Function::new(new.clone(), log))?;
    set(
        "encode",
        Function::new(new.clone(), |text: String| Out(text.into_bytes())),
    )?;
    set(
        "text",
        Function::new(new.clone(), |bytes: Given| {
            String::from_utf8_lossy(slice(&bytes)).into_owned()
        }),
    )?;
    set(
        "hex",
        Function::new(new.clone(), |bytes: Given| {
            let digit = |it: u8| char::from(b"0123456789abcdef"[usize::from(it)]);
            let bytes = slice(&bytes).iter();
            let digits = bytes.flat_map(|byte| [digit(byte >> 4), digit(byte & 15)]);
            digits.collect::<String>()
        }),
    )?;
    set(
        "fromHex",
        Function::new(new.clone(), |cx: Ctx<'js>, text: String| {
            let digits = text.bytes().filter(|it| !it.is_ascii_whitespace());
            let digits = digits.map(|it| char::from(it).to_digit(16).map(|it| it as u8));
            let digits: Option<Vec<u8>> = digits.collect();
            match digits.filter(|digits| digits.len() % 2 == 0) {
                Some(digits) => Ok(Out(digits.chunks(2).map(|it| it[0] << 4 | it[1]).collect())),
                None => Err(Exception::throw_type(&cx, "This is no hexadecimal text")),
            }
        }),
    )?;
    set(
        "base64",
        Function::new(new.clone(), |bytes: Given, for_url: bool| match for_url {
            true => URL_SAFE_NO_PAD.encode(slice(&bytes)),
            false => STANDARD.encode(slice(&bytes)),
        }),
    )?;
    set(
        "fromBase64",
        Function::new(new.clone(), |cx: Ctx<'js>, text: String| {
            // Either alphabet, with its padding or without, as it is met.
            let mut text = text.into_bytes();
            text.retain(|it| !it.is_ascii_whitespace());
            for it in &mut text {
                *it = match *it {
                    b'-' => b'+',
                    b'_' => b'/',
                    it => it,
                };
            }
            let any = GeneralPurposeConfig::new()
                .with_decode_padding_mode(DecodePaddingMode::Indifferent)
                .with_decode_allow_trailing_bits(true);
            let bytes = GeneralPurpose::new(&alphabet::STANDARD, any).decode(text);
            let bytes = bytes.map(Out);
            bytes.map_err(|_| Exception::throw_type(&cx, "This is no Base64"))
        }),
    )?;
    set(
        "hash",
        Function::new(new.clone(), |kind: String, data: Given| {
            let data = slice(&data);
            Out(match &*kind {
                "md5" => Md5::digest(data).to_vec(),
                "sha1" => Sha1::digest(data).to_vec(),
                "sha256" => Sha256::digest(data).to_vec(),
                _ => Sha512::digest(data).to_vec(),
            })
        }),
    )?;
    set(
        "hmac",
        Function::new(new.clone(), |kind: String, key: Given, data: Given| {
            let (key, data) = (slice(&key), slice(&data));
            Out(match &*kind {
                "sha1" => hmac::<Sha1>(key, data),
                "sha256" => hmac::<Sha256>(key, data),
                _ => hmac::<Sha512>(key, data),
            })
        }),
    )?;
    let crypt = |cx: Ctx<'js>, encrypts: bool, mode: String, key: Given, iv: Given, data: Given| {
        let (key, iv, data) = (slice(&key), slice(&iv), slice(&data));
        let done = match key.len() {
            16 => aes::<Aes128>(encrypts, &mode, key, iv, data),
            24 => aes::<Aes192>(encrypts, &mode, key, iv, data),
            32 => aes::<Aes256>(encrypts, &mode, key, iv, data),
            long => Err(format!(
                "A key of AES has 16, 24 or 32 bytes, and this one {long}"
            )),
        };
        done.map(Out)
            .map_err(|why| Exception::throw_type(&cx, &why))
    };
    set("aes", Function::new(new.clone(), crypt))?;
    set(
        "isHeader",
        Function::new(new.clone(), |name: String, value: String| {
            http::HeaderName::from_bytes(name.as_bytes()).is_ok()
                && http::HeaderValue::from_str(&value).is_ok()
        }),
    )?;
    set(
        "isMethod",
        Function::new(new.clone(), |name: String| {
            http::Method::from_bytes(name.as_bytes()).is_ok()
        }),
    )?;
    set(
        "readForm",
        Function::new(new.clone(), |cx: Ctx<'js>, text: String| {
            let pairs = Array::new(cx.clone())?;
            for (at, (name, value)) in url::form_urlencoded::parse(text.as_bytes()).enumerate() {
                pairs.set(at, vec![name.into_owned(), value.into_owned()])?;
            }
            rquickjs::Result::Ok(pairs)
        }),
    )?;
    set(
        "writeForm",
        Function::new(new.clone(), |names_and_values: Vec<String>| {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            for pair in names_and_values.chunks_exact(2) {
                form.append_pair(&pair[0], &pair[1]);
            }
            form.finish()
        }),
    )?;
    set(
        "uuid",
        Function::new(new, || uuid::Uuid::new_v4().to_string()),
    )?;
    Ok(it)
}

/// The beginning of a text, in no more than so many bytes.
pub(crate) fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn hmac<H: Digest + HashBlock>(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut block = vec![0; H::block_size()];
    if key.len() > block.len() {
        let key = H::digest(key);
        block[..key.len()].copy_from_slice(&key);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let with = |mask: u8| block.iter().map(|it| it ^ mask).collect::<Vec<_>>();
    let inner = H::new().chain_update(with(0x36)).chain_update(data);
    let outer = H::new().chain_update(with(0x5c));
    outer.chain_update(inner.finalize()).finalize().to_vec()
}

const BLOCK: usize = 16;

/// AES with PKCS#7 padding, or as GCM with its tag of 16 bytes at the end.
fn aes<C>(encrypts: bool, mode: &str, key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, String>
where
    C: BlockCipher + BlockSizeUser<BlockSize = U16> + BlockEncrypt + BlockDecrypt + KeyInit,
{
    if mode == "gcm" {
        let key = GenericArray::from_slice(key);
        let done = match (iv.len(), encrypts) {
            (12, true) => AesGcm::<C, U12>::new(key).encrypt(GenericArray::from_slice(iv), data),
            (12, false) => AesGcm::<C, U12>::new(key).decrypt(GenericArray::from_slice(iv), data),
            (16, true) => AesGcm::<C, U16>::new(key).encrypt(GenericArray::from_slice(iv), data),
            (16, false) => AesGcm::<C, U16>::new(key).decrypt(GenericArray::from_slice(iv), data),
            (long, _) => {
                return Err(format!(
                    "The iv of GCM has 12 or 16 bytes, and this one {long}"
                ))
            }
        };
        return done.map_err(|_| NOT_DECRYPTED.into());
    }
    let chains = match mode {
        "cbc" if iv.len() == BLOCK => true,
        "cbc" => {
            return Err(format!(
                "The iv of CBC has 16 bytes, and this one {}",
                iv.len()
            ))
        }
        "ecb" => false,
        _ => return Err("mode is \"cbc\", \"ecb\" or \"gcm\"".into()),
    };
    let cipher = C::new(GenericArray::from_slice(key));
    let mut before = if chains { iv.to_vec() } else { vec![0; BLOCK] };
    let mut out = data.to_vec();
    let xor = |block: &mut [u8], with: &[u8]| block.iter_mut().zip(with).for_each(|(a, b)| *a ^= b);
    if encrypts {
        let pad = BLOCK - data.len() % BLOCK;
        out.resize(data.len() + pad, pad as u8);
        for block in out.chunks_exact_mut(BLOCK) {
            if chains {
                xor(block, &before);
            }
            cipher.encrypt_block(Block::<C>::from_mut_slice(block));
            before.copy_from_slice(block);
        }
        return Ok(out);
    }
    if data.is_empty() || data.len() % BLOCK != 0 {
        return Err(format!(
            "AES writes blocks of 16 bytes, and this has {}",
            data.len()
        ));
    }
    for (block, came) in out.chunks_exact_mut(BLOCK).zip(data.chunks_exact(BLOCK)) {
        cipher.decrypt_block(Block::<C>::from_mut_slice(block));
        if chains {
            xor(block, &before);
            before.copy_from_slice(came);
        }
    }
    let pad = usize::from(out[out.len() - 1]);
    let text = out.len().wrapping_sub(pad);
    if pad == 0 || pad > BLOCK || out[text..].iter().any(|it| usize::from(*it) != pad) {
        return Err(NOT_DECRYPTED.into());
    }
    out.truncate(text);
    Ok(out)
}

const NOT_DECRYPTED: &str = "This was not encrypted with that key, iv and mode";

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
