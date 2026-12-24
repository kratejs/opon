// The operations of bench.rs through JavaScript: node examples/bench.js
let sink=0, S;
function b(name,n,f){if(!name.includes(process.argv[2]??""))return;f(n);f(n);let best=1e9;for(let r=0;r<9;r++){const t=process.hrtime.bigint();f(n);const d=Number(process.hrtime.bigint()-t)/n;if(d<best)best=d}console.log(name+"\t"+best.toFixed(1))}
let s=123456789n;function rnd64(){s^=(s<<13n)&0xffffffffffffffffn;s^=s>>7n;s^=(s<<17n)&0xffffffffffffffffn;return s}
function big(bits){let h="";for(let i=0;i<bits/64;i++)h+=(rnd64()|(i==0?1n<<63n:0n)).toString(16).padStart(16,"0");return BigInt("0x"+h)}
const fb=new Float64Array(1),ub=new BigUint64Array(fb.buffer);
const N=1<<16;const R=[],SM=[],I=[],RS=[],SS=[],IS=[],MID=[],P1=[],P2=[];
while(R.length<N){ub[0]=rnd64();if(Number.isFinite(fb[0]))R.push(fb[0])}
for(let i=0;i<N;i++){SM.push(Number(rnd64()%100000000n)/1000+0.0005*0);I.push(Number(rnd64()%2147483648n));MID.push(Number(rnd64()%1000000n)/1e4-50);P1.push(Number(rnd64()%1000000n)/1e4+0.01);P2.push(Number(rnd64()%200000n)/1e4-10)}
for(const x of R)RS.push(" "+x);for(const x of SM)SS.push(" "+x);for(const x of I)IS.push(" "+x);
// Defeat the number-string cache: 65536 distinct values exceed it.
b("tostr_random",N,n=>{for(let i=0;i<n;i++)sink+=String(R[i]).length});
b("tostr_short",N,n=>{for(let i=0;i<n;i++)sink+=String(SM[i]).length});
b("tostr_int",N,n=>{for(let i=0;i<n;i++)sink+=String(I[i]).length});
b("tofixed2",N,n=>{for(let i=0;i<n;i++)sink+=SM[i].toFixed(2).length});
b("toprec10",N,n=>{for(let i=0;i<n;i++)sink+=SM[i].toPrecision(10).length});
b("radix16",N,n=>{for(let i=0;i<n;i++)sink+=I[i].toString(16).length});
b("parse_random",N,n=>{for(let i=0;i<n;i++)sink+=Number(RS[i])});
b("parse_short",N,n=>{for(let i=0;i<n;i++)sink+=Number(SS[i])});
b("parse_int",N,n=>{for(let i=0;i<n;i++)sink+=Number(IS[i])});
for(const f of ["sin","cos","tan","exp","log","atan","tanh","cbrt"]){const g=new Function("A","n","let s=0;for(let i=0;i<n;i++)s+=Math."+f+"(A[i]);return s");b(f,N,n=>{sink+=g(f=="log"?P1:MID,n)||0})}
b("pow",N,n=>{let s=0;for(let i=0;i<n;i++)s+=Math.pow(P1[i],P2[i]);sink+=s});
for(const [bits,k] of [[64,100000],[1024,50000],[100000,30],[3000000,1]]){
 if(!["mul_","sqr_","div_","bigstr_","bigparse_"].some(p=>(p+bits).includes(process.argv[2]??"")))continue;
 const a=big(bits),c=big(bits),d=a*c+c/3n;const str=String(a),Q=[a,c];
 b("mul_"+bits,k,n=>{for(let i=0;i<n;i++)S=a*c});
 b("sqr_"+bits,k,n=>{for(let i=0;i<n;i++)S=Q[i&1]*Q[i&1]});
 b("div_"+bits,k,n=>{for(let i=0;i<n;i++)S=d/c});
 b("bigstr_"+bits,k,n=>{for(let i=0;i<n;i++)S=a.toString()});
 b("bigparse_"+bits,k,n=>{for(let i=0;i<n;i++)S=BigInt(str)});
}
b("dateparse_iso",N,n=>{for(let i=0;i<n;i++)sink+=Date.parse("2020-01-01T10:20:30.000Z")});
if(sink===1)console.log(sink,S);
