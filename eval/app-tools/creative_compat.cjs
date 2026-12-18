// Run with node creative_compat.cjs. This is a contract test with stub
// documents, not a claim that the indicated Adobe releases have been installed.
const fs=require('node:fs'), path=require('node:path'),vm=require('node:vm');
const assert=require('node:assert/strict');
const root=path.resolve(__dirname,'../../app/src-tauri/src/computer');
const read=n=>fs.readFileSync(path.join(root,n+'.jsx'),'utf8');
const host=read('adobe_host');
let cases=0;
function simulate(ai,version,ops,options={}){
  const source=ai?'D:\\fixtures\\case.ai':'D:\\fixtures\\case.psd';
  const input={ai,source};
  if(ops)Object.assign(input,{work:source+'.working',steps:ops});
  const unit={as:()=>64};
  const doc={fullName:{fsName:options.switched?'another':source}, saved:!options.dirty,
    layers:[],width:unit,height:unit,resolution:72,mode:'RGB',artboards:[{name:'A',artboardRect:[0,0,64,-64]}],
    pageItems:[],pathItems:{add(){}},placedItems:[],textFrames:{add(){}},artLayers:{add(){}},resizeImage(){}};
  const app={version,activeDocument:doc,documents:[doc]};
  const ctx={app,params:input};
  const body=read(ai?'illustrator':'photoshop');
  const actual=JSON.parse(vm.runInNewContext('('+host+')(params,'+body+')',ctx,{timeout:800}));
  assert.equal(app.userInteractionLevel,undefined);
  assert.equal(app.displayDialogs,undefined);
  cases++;
  return actual;
}
for(const [ai,versions] of [[true,['26.0','27.8.1','31.0','99.4']],[false,['23.0','24.7','28.1','99.4']]]){
  for(const v of versions){
    const r=simulate(ai,v);
    assert.equal(r.v,v);
    assert.equal(r.caps.text,true);
    assert.equal(r.caps.png,false);
    assert.equal(r.caps.groups,false);
    assert.equal(simulate(ai,v,[{op:'group'}]).error,'groups unavailable');
    assert.match(simulate(ai,v,null,{dirty:true}).error,/save pending/);
    assert.match(simulate(ai,v,null,{switched:true}).error,/wrong active/);
    if(ai){
      assert.equal(r.caps.curves,true);
      assert.equal(r.caps.gradients,false);
      assert.equal(simulate(ai,v,[{op:'rect',gradient:['#112233','#223344']}]).error,'gradients unavailable');
      assert.equal(simulate(ai,v,[{op:'board'}]).error,'new artboards unavailable');
    } else {
      assert.equal(r.caps.resize,true);
      assert.equal(r.caps.canvas,false);
      assert.equal(simulate(ai,v,[{op:'canvas'}]).error,'image sizing unavailable');
    }
  }
}
console.log('Verified '+cases+' simulated interface and guard cases.');
