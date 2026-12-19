// ES3, fixed source only. Neither scripts nor method names come from the task.
// Batch jobs use a private copy. Live edits the active canvas and saves only on explicit request.
function (p, adapter) {
    var copy=null, original, oldLevel, changedLevel=false, index=0, appAI=p.ai;
    var start=new Date().getTime();
    function budget(){need(new Date().getTime()-start<6500,"execution budget exceeded");}
    function fail(s){throw Error(s);}
    function need(b,s){if(!b)fail(s);}
    function eq(a,b){return String(a).replace(/\//g,"\\").toLowerCase()===String(b).replace(/\//g,"\\").toLowerCase();}
    function check(d,path){need(d && eq(d.fullName.fsName,path),"wrong active document");}
    function quote(s){
        return '"'+String(s).replace(/[\x00-\x1f\\"]/g,function(c){return "\\u"+("0000"+c.charCodeAt(0).toString(16)).slice(-4);})+'"';
    }
    function pack(v){
        var i,a=[];
        if(v===null||v===undefined)return "null";
        if(typeof v==="string")return quote(v);
        if(typeof v==="boolean")return v?"true":"false";
        if(typeof v==="number")return isFinite(v)?String(Math.round(v*100)/100):"null";
        if(v instanceof Array){
            for(i=0;i<v.length;i++)a.push(pack(v[i]));
            return "["+a.join(",")+"]";
        }
        for(i in v)if(v.hasOwnProperty(i))a.push(quote(i)+":"+pack(v[i]));
        return "{"+a.join(",")+"}";
    }
    function attempt(f,def){try{return f();}catch(e){return def;}}
    function method(o,k){return attempt(function(){return o[k]!=null;},false);}
    function one(rows,name,optional){
        var j,hit=null;
        for(j=0;j<rows.length;j++)if(rows[j].name===name){
            need(!hit,"ambiguous name: "+name);
            hit=rows[j];
        }
        need(optional||hit,"unknown name: "+name);
        return hit;
    }
    function rgb(hex){
        need(/^#[0-9a-f]{6}$/i.test(hex),"expected #RRGGBB");
        return [parseInt(hex.substr(1,2),16),parseInt(hex.substr(3,2),16),parseInt(hex.substr(5,2),16)];
    }
    var helpers={need:need,one:one,method:method,attempt:attempt,rgb:rgb,pack:pack};
    function closeOwn(){
        if(copy){
            check(copy,p.work);
            copy.close(SaveOptions.DONOTSAVECHANGES);
            copy=null;
        }
    }
    function openOwn(){
        var f=new File(p.work);
        need(f.exists&&!f.alias,"invalid workspace");
        var got=app.open(f);
        check(got,p.work);copy=got;
        check(app.activeDocument,p.work);
        return adapter(copy,helpers);
    }
    // Live uses the foreground document in place. A logical
    // fingerprint is round-tripped by the host, never by the planner.
    function canvas(){
        var i,doc,a,key,view,empty=!app.documents.length,names=[];
        if(empty){
            if(!p.steps)return pack({v:String(app.version),key:"empty",view:{empty:true}});
            need(p.key==="empty"&&p.create,"no active document");
            var size=p.create;
            doc=appAI?app.documents.add(DocumentColorSpace.RGB,size.w,size.h):
                app.documents.add(UnitValue(size.w,"px"),UnitValue(size.h,"px"),72);
        }else{
            need(!p.create,"document already open");
            doc=app.activeDocument;
        }
        function checkCanvas(){
            need(app.activeDocument===doc,"active document changed");
            for(var j=0;j<app.documents.length;j++)
                need(app.documents[j]===doc||app.documents[j].name!==doc.name,"ambiguous document name");
        }
        checkCanvas();
        helpers.live=true;
        a=adapter(doc,helpers);
        // Saving a complex document does not require editable object addresses.
        // Never use a reduced fingerprint to authorize an object edit or PNG.
        var fileOnly=false,structure;
        try{a.limit();view=a.snapshot();structure=a.verify();}
        catch(unreadable){
            if(empty || (p.steps && (p.steps.length || !(p.save || p.mode==="save_as"))))throw unreadable;
            fileOnly=true;
            view={fileOnly:true,name:doc.name};
            structure=appAI?[doc.pageItems.length,doc.artboards.length,doc.layers.length]:
                [String(doc.width),String(doc.height),doc.layers.length];
        }
        function canSave(){
            return attempt(function(){
                var file=doc.fullName;
                return (appAI?/\.ai$/i:/\.ps[db]$/i).test(file.name)&&file.exists&&!file.alias&&!!doc.path.fsName;
            },false);
        }
        view.canSave=canSave();view.saved=doc.saved;
        key=pack([doc.name,attempt(function(){return doc.fullName.fsName;},""),attempt(function(){return doc.id;},null),app.documents.length,view,structure]);
        if(!p.steps)return pack({v:String(app.version),key:key,view:view,caps:a.caps});
        need(empty||p.key===key,"document changed, observe again");
        if(p.save)need(view.canSave,"use Save As for a new document");
        if(appAI){
            oldLevel=app.userInteractionLevel;
            app.userInteractionLevel=UserInteractionLevel.DONTDISPLAYALERTS;
        }else{
            oldLevel=app.displayDialogs;
            app.displayDialogs=DialogModes.NO;
        }
        changedLevel=true;
        for(i=0;i<p.steps.length;i++){
            budget();index=i+1;checkCanvas();
            a.apply(p.steps[i]);
            names.push(p.steps[i].op);
        }
        checkCanvas();if(!fileOnly)a.limit();
        if(!fileOnly&&appAI&&method(app,"redraw"))app.redraw();
        else if(!fileOnly&&!appAI&&method(app,"refresh"))app.refresh();
        checkCanvas();
        if(p.output){
            budget();
            var dest=new File(p.output);
            need(eq(dest.fsName,p.output)&&!dest.exists&&!dest.alias,"invalid output or file already exists");
            if(p.mode==="png"){
                var current=appAI?doc.artboards.getActiveArtboardIndex():0;
                try{a.png(p.output,p.board,p.scale);}
                finally{if(appAI)doc.artboards.setActiveArtboardIndex(current);}
            }else{
                need(p.mode==="save_as","unsupported output");
                if(appAI)doc.saveAs(dest,new IllustratorSaveOptions());
                else doc.saveAs(dest,new PhotoshopSaveOptions(),false,Extension.LOWERCASE);
                check(doc,p.output);need(doc.saved,"save as not confirmed");
            }
            checkCanvas();need(new File(p.output).exists,"missing output");
            return pack({v:String(app.version),view:fileOnly?{fileOnly:true,saved:doc.saved}:a.snapshot(),published:true});
        }
        if(p.save){
            budget();need(canSave(),"original file unavailable");
            doc.save();checkCanvas();
            need(doc.saved&&canSave(),"save not confirmed");
        }
        return pack({v:String(app.version),steps:names,view:fileOnly?{fileOnly:true,saved:doc.saved}:a.snapshot(),saved:!!p.save});
    }
    try {
        if(p.live)return canvas();
        need(app.documents.length>0,"no active document");
        original=app.activeDocument;
        check(original,p.source);
        need(original.saved,"save pending changes first");
        var orig=adapter(original,helpers),i,m;
        orig.limit();
        if(!p.work)return pack({v:String(app.version),caps:orig.caps,view:orig.snapshot()});
        // Feature probes instead of product years. Refuse a missing optional
        // feature before opening the working copy or changing preferences.
        var c=orig.caps;
        if(p.png)need(c.png,"PNG unavailable");
        for(i=0;i<p.steps.length;i++){
            var o=p.steps[i];
            if(o.gradient)need(c.gradients,"gradients unavailable");
            if(o.radius)need(c.roundRect,"round corners unavailable");
            if(o.op==="group"||o.op==="clip")need(c.groups,"groups unavailable");
            if(o.op==="text")need(c.text,"text unavailable");
            if(o.op==="board")need(c.artboards,"new artboards unavailable");
            if(o.op==="path"||o.op==="star"||o.op==="polygon")need(c.curves,"paths unavailable");
            if(o.op==="canvas"||o.op==="resize")need(c[o.op],"image sizing unavailable");
        }
        need(!eq(p.work,p.source),"invalid copy");
        for(i=0;i<app.documents.length;i++){
            m=attempt(function(){return app.documents[i].fullName.fsName;},"");
            need(!eq(m,p.work),"copy already in use");
        }
        if(appAI){
            oldLevel=app.userInteractionLevel;
            app.userInteractionLevel=UserInteractionLevel.DONTDISPLAYALERTS;
        }else{
            oldLevel=app.displayDialogs;
            app.displayDialogs=DialogModes.NO;
        }
        changedLevel=true;
        var job=openOwn(),names=[];
        for(i=0;i<p.steps.length;i++){
            budget();index=i+1;
            check(app.activeDocument,p.work);
            job.apply(p.steps[i]);
            names.push(p.steps[i].op);
        }
        check(app.activeDocument,p.work);
        job.limit();budget();copy.save();
        need(copy.saved,"save not confirmed");
        var desired=job.verify();
        closeOwn();
        budget();job=openOwn();
        need(job.verify()===desired,"saved structure differs on reopen");
        var finalView=job.snapshot();
        budget();if(p.png)job.png(p.png,p.board,p.scale);
        closeOwn();
        check(app.activeDocument,p.source);
        return pack({v:String(app.version),reopened:true,steps:names,view:finalView});
    }catch(e){
        return pack({error:String(e.message||e).slice(0,240),at:index,line:e.line||0});
    }finally{
        try{closeOwn();}catch(ignore){}
        if(changedLevel){
            if(appAI)app.userInteractionLevel=oldLevel;
            else app.displayDialogs=oldLevel;
        }
    }
}
