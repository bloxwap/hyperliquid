#include <stdint.h>
#include <stddef.h>
#ifdef __wasm__
void* memcpy(void*d,const void*s,size_t n){unsigned char*a=d;const unsigned char*b=s;while(n--)*a++=*b++;return d;}
void* memmove(void*d,const void*s,size_t n){unsigned char*a=d;const unsigned char*b=s;if(a<b)while(n--)*a++=*b++;else while(n--)a[n]=b[n];return d;}
void* memset(void*d,int c,size_t n){unsigned char*a=d;while(n--)*a++=c;return d;}
int memcmp(const void*x,const void*y,size_t n){const unsigned char*a=x,*b=y;while(n--){if(*a!=*b)return *a-*b;a++;b++;}return 0;}
size_t strlen(const char*s){size_t n=0;while(s[n])n++;return n;}
#endif
#include "lib/src/secp256k1.c"
/* RFC 6979 nonce, same bytes as secp256k1_nonce_function_rfc6979(no extra data), but each HMAC key schedule is hashed once. */
static void mac(const secp256k1_hmac_sha256*k,const unsigned char*v,int sep,const unsigned char*key64,unsigned char*out){secp256k1_hmac_sha256 h=*k;unsigned char s=(unsigned char)sep;secp256k1_hmac_sha256_write(&h,v,32);if(key64){secp256k1_hmac_sha256_write(&h,&s,1);secp256k1_hmac_sha256_write(&h,key64,64);}secp256k1_hmac_sha256_finalize(&h,out);}
static int nonce_fast(unsigned char*n32,const unsigned char*m,const unsigned char*k32,const unsigned char*algo,void*data,unsigned int counter){
 unsigned char kd[64],K[32],V[32];secp256k1_hmac_sha256 h;
 if(counter||algo||data)return secp256k1_nonce_function_rfc6979(n32,m,k32,algo,data,counter);
 memcpy(kd,k32,32);memcpy(kd+32,m,32);memset(V,1,32);memset(K,0,32);
 secp256k1_hmac_sha256_initialize(&h,K,32);mac(&h,V,0,kd,K);
 secp256k1_hmac_sha256_initialize(&h,K,32);mac(&h,V,0,NULL,V);mac(&h,V,1,kd,K);
 secp256k1_hmac_sha256_initialize(&h,K,32);mac(&h,V,0,NULL,V);mac(&h,V,0,NULL,n32);
 secp256k1_memclear(kd,64);secp256k1_memclear(K,32);secp256k1_memclear(V,32);secp256k1_memclear(&h,sizeof h);return 1;}
#ifndef NF
#define NF nonce_fast
#endif
#define EX __attribute__((visibility("default")))
static unsigned char buf[256]; static unsigned char ctxmem[1024] __attribute__((aligned(16))); static secp256k1_context*ctx;
EX unsigned char* io(void){return buf;}
EX int init(void){ if(secp256k1_context_preallocated_size(SECP256K1_CONTEXT_NONE)>sizeof ctxmem)return 0; ctx=secp256k1_context_preallocated_create(ctxmem,SECP256K1_CONTEXT_NONE);return 1;}
/* Clears the stack the previous call used. secp256k1_scalar_inverse leaves the inverse nonce there, which gives away the key. */
#define NOINLINE __attribute__((noinline))
static NOINLINE void wipe_stack(void){ volatile uint64_t a[1024]; for(int i=0;i<1024;i++)a[i]=0; }
static NOINLINE int do_sign(void){ secp256k1_ecdsa_recoverable_signature s;int r;secp256k1_scalar h;
  /* RFC 6979 bits2octets: reduce the hash mod n before deriving the nonce, because nonce_fast does not. */
  secp256k1_scalar_set_b32(&h,buf,NULL);secp256k1_scalar_get_b32(buf,&h);
  if(!secp256k1_ecdsa_sign_recoverable(ctx,&s,buf,buf+32,NF,NULL))return -1; secp256k1_ecdsa_recoverable_signature_serialize_compact(ctx,buf+64,&r,&s);return r;}
static NOINLINE int do_blind(void){return secp256k1_context_randomize(ctx,buf);}
static NOINLINE int do_valid(void){return secp256k1_ec_seckey_verify(ctx,buf+32);}
static NOINLINE int do_pub(void){ secp256k1_pubkey p; size_t n=65; if(!secp256k1_ec_pubkey_create(ctx,&p,buf+32))return 0; return secp256k1_ec_pubkey_serialize(ctx,buf+128,&n,&p,SECP256K1_EC_UNCOMPRESSED);}
/* buf: [0..32) hash, [32..64) key, [64..128) sig out; returns recid or -1 */
EX int sign(void){int r=do_sign();wipe_stack();return r;}
/* [0..32) = fresh random seed: re-blinds ecmult_gen. */
EX int blind(void){int r=do_blind();wipe_stack();return r;}
EX int valid(void){int r=do_valid();wipe_stack();return r;}
/* [128..193) = uncompressed public key out. */
EX int pub(void){int r=do_pub();wipe_stack();return r;}
